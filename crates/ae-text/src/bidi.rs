#![forbid(unsafe_code)]

//! UAX #9 bidirectional resolution using ICU4X `Bidi_Class`.
//!
//! CSS Writing Modes 4 §2 sets the paragraph embedding level from `direction`
//! (rules P2 and P3 are skipped) except for `unicode-bidi: plaintext`. Explicit
//! embeddings and isolates implement `embed`, `isolate`, `bidi-override`, and
//! `isolate-override`. Rules applied: X, W1–W7, N0–N2, I1–I2, L1.

use icu_properties::props::{BidiClass, EnumeratedProperty};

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

const MAX_DEPTH: u8 = 125;

/// One resolved embedding level per Unicode scalar, in logical order.
///
/// Levels follow I1/I2. Embedding controls inserted for `unicode-bidi` are not
/// included in the result.
#[must_use]
pub fn resolved_levels(text: &str, params: BidiParams) -> Vec<u8> {
    let (wrapped, prefix) = wrap_controls(text, params);
    let levels = resolve_paragraphs(&wrapped, params);
    let skip = prefix.chars().count();
    let keep = text.chars().count();
    levels.into_iter().skip(skip).take(keep).collect()
}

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

fn resolve_paragraphs(text: &str, params: BidiParams) -> Vec<u8> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (byte, ch) in &chars {
        if *ch == '\n' || *ch == '\u{2029}' {
            let end = byte + ch.len_utf8();
            resolve_one(&text[start..end], params, &mut out);
            start = end;
        }
    }
    if start < text.len() || text.is_empty() {
        resolve_one(&text[start..], params, &mut out);
    }
    out
}

fn resolve_one(paragraph: &str, params: BidiParams, out: &mut Vec<u8>) {
    let base = paragraph_level(paragraph, params);
    let mut units = explicit_levels(paragraph, base);
    let sequences = isolating_runs(&units, base);
    for sequence in sequences {
        resolve_sequence(&mut units, &sequence, base);
    }
    apply_l1(&mut units, base);
    out.extend(units.iter().map(|unit| unit.level));
}

fn paragraph_level(paragraph: &str, params: BidiParams) -> u8 {
    if params.unicode_bidi != UnicodeBidi::Plaintext {
        return u8::from(params.base == BaseDirection::Rtl);
    }
    first_strong_level(paragraph).unwrap_or(0)
}

fn first_strong_level(text: &str) -> Option<u8> {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let class = BidiClass::for_char(chars[index]);
        if is_isolate_initiator(class) {
            index = skip_isolate(&chars, index);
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
            removed: false,
        };
        let mut levels = LevelStack {
            stack: &mut stack,
            overflow_isolate: &mut overflow_isolate,
            overflow_embedding: &mut overflow_embedding,
            valid_isolate: &mut valid_isolate,
        };
        apply_explicit(original, &chars, index, &mut unit, &mut levels, base);
        units.push(unit);
    }
    units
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

struct LevelStack<'a> {
    stack: &'a mut Vec<StackEntry>,
    overflow_isolate: &'a mut u32,
    overflow_embedding: &'a mut u32,
    valid_isolate: &'a mut u32,
}

fn apply_explicit(
    class: BidiClass,
    chars: &[char],
    index: usize,
    unit: &mut Unit,
    levels: &mut LevelStack<'_>,
    base: u8,
) {
    if let Some((isolate, status, odd)) = directional_push(class) {
        push_embedding(
            levels.stack,
            unit,
            levels.overflow_isolate,
            levels.overflow_embedding,
            isolate,
            status,
            odd,
        );
        if isolate {
            note_isolate_push(levels.valid_isolate, *levels.overflow_isolate);
        }
        return;
    }
    if class == BidiClass::FirstStrongIsolate {
        let odd = first_strong_level(&chars_after(chars, index)) == Some(1);
        push_embedding(
            levels.stack,
            unit,
            levels.overflow_isolate,
            levels.overflow_embedding,
            true,
            Override::None,
            odd,
        );
        note_isolate_push(levels.valid_isolate, *levels.overflow_isolate);
        return;
    }
    if class == BidiClass::PopDirectionalIsolate {
        pop_isolate(
            levels.stack,
            unit,
            levels.overflow_isolate,
            levels.overflow_embedding,
            levels.valid_isolate,
            base,
        );
        return;
    }
    if class == BidiClass::PopDirectionalFormat {
        pop_embedding(
            levels.stack,
            unit,
            levels.overflow_isolate,
            levels.overflow_embedding,
        );
        return;
    }
    apply_override(levels.stack, unit);
}

fn chars_after(chars: &[char], index: usize) -> String {
    chars[index + 1..].iter().collect()
}

fn note_isolate_push(valid_isolate: &mut u32, overflow_isolate: u32) {
    if overflow_isolate == 0 {
        *valid_isolate = valid_isolate.saturating_add(1);
    }
}

fn push_embedding(
    stack: &mut Vec<StackEntry>,
    unit: &mut Unit,
    overflow_isolate: &mut u32,
    overflow_embedding: &mut u32,
    isolate: bool,
    status: Override,
    odd: bool,
) {
    let current = stack_level(stack, 0);
    let next = if odd {
        next_odd(current)
    } else {
        next_even(current)
    };
    unit.level = current;
    if next <= MAX_DEPTH && *overflow_isolate == 0 && *overflow_embedding == 0 {
        stack.push(StackEntry {
            level: next,
            status,
            isolate,
        });
        if isolate {
            unit.level = next;
            unit.removed = false;
        } else {
            unit.removed = true;
        }
    } else if isolate {
        *overflow_isolate = overflow_isolate.saturating_add(1);
    } else if *overflow_isolate == 0 {
        *overflow_embedding = overflow_embedding.saturating_add(1);
        unit.removed = true;
    } else {
        unit.removed = !isolate;
    }
}

fn pop_isolate(
    stack: &mut Vec<StackEntry>,
    unit: &mut Unit,
    overflow_isolate: &mut u32,
    overflow_embedding: &mut u32,
    valid_isolate: &mut u32,
    base: u8,
) {
    if *overflow_isolate > 0 {
        *overflow_isolate -= 1;
    } else if *valid_isolate > 0 {
        *overflow_embedding = 0;
        while stack.last().is_some_and(|entry| !entry.isolate) {
            stack.pop();
        }
        stack.pop();
        *valid_isolate -= 1;
    }
    unit.level = stack_level(stack, base);
}

fn pop_embedding(
    stack: &mut Vec<StackEntry>,
    unit: &mut Unit,
    overflow_isolate: &mut u32,
    overflow_embedding: &mut u32,
) {
    unit.removed = true;
    if *overflow_isolate > 0 {
        unit.level = stack_level(stack, 0);
        return;
    }
    if *overflow_embedding > 0 {
        *overflow_embedding -= 1;
        unit.level = stack_level(stack, 0);
        return;
    }
    if stack.last().is_some_and(|entry| !entry.isolate) && stack.len() > 1 {
        stack.pop();
    }
    unit.level = stack_level(stack, 0);
}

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

fn isolating_runs(units: &[Unit], base: u8) -> Vec<RunSeq> {
    let mut runs = Vec::new();
    let mut index = 0;
    while index < units.len() {
        if units[index].removed {
            index += 1;
            continue;
        }
        let level = units[index].level;
        let start = index;
        index += 1;
        while index < units.len() && (units[index].removed || units[index].level == level) {
            if !units[index].removed && units[index].level != level {
                break;
            }
            if units[index].removed {
                index += 1;
                continue;
            }
            index += 1;
        }
        runs.push(start..index);
    }
    let mut sequences = Vec::new();
    let mut used = vec![false; runs.len()];
    for run_index in 0..runs.len() {
        if used[run_index] {
            continue;
        }
        let mut chain = vec![run_index];
        used[run_index] = true;
        loop {
            let last = *chain.last().unwrap_or(&run_index);
            let end = last_live(units, &runs[last]);
            let Some(end) = end else { break };
            if !is_isolate_initiator(units[end].original) {
                break;
            }
            let Some(pdi) = matching_pdi(units, end) else {
                break;
            };
            let Some(next) = runs
                .iter()
                .position(|run| first_live(units, run) == Some(pdi))
            else {
                break;
            };
            if used[next] {
                break;
            }
            used[next] = true;
            chain.push(next);
        }
        let indices = chain
            .iter()
            .flat_map(|run| live_indices(units, &runs[*run]))
            .collect::<Vec<_>>();
        let sos = boundary_class(units, indices.first().copied(), base, true);
        let eos = boundary_class(units, indices.last().copied(), base, false);
        sequences.push(RunSeq { indices, sos, eos });
    }
    sequences
}

fn live_indices(units: &[Unit], run: &std::ops::Range<usize>) -> Vec<usize> {
    run.clone().filter(|index| !units[*index].removed).collect()
}

fn first_live(units: &[Unit], run: &std::ops::Range<usize>) -> Option<usize> {
    run.clone().find(|index| !units[*index].removed)
}

fn last_live(units: &[Unit], run: &std::ops::Range<usize>) -> Option<usize> {
    run.clone().rev().find(|index| !units[*index].removed)
}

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

fn boundary_class(units: &[Unit], edge: Option<usize>, base: u8, start: bool) -> BidiClass {
    let edge = edge.unwrap_or(0);
    let own = units.get(edge).map_or(base, |unit| unit.level);
    let neighbor = if start {
        previous_level(units, edge).unwrap_or(base)
    } else {
        next_level(units, edge).unwrap_or(base)
    };
    let higher = own.max(neighbor);
    if higher.is_multiple_of(2) {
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

fn resolve_sequence(units: &mut [Unit], sequence: &RunSeq, _base: u8) {
    if sequence.indices.is_empty() {
        return;
    }
    let mut classes: Vec<BidiClass> = sequence
        .indices
        .iter()
        .map(|index| units[*index].class)
        .collect();
    weak_rules(&mut classes, sequence.sos);
    let embedding = embedding_class(units, sequence);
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

fn embedding_class(units: &[Unit], sequence: &RunSeq) -> BidiClass {
    let level = sequence
        .indices
        .first()
        .and_then(|index| units.get(*index))
        .map_or(0, |unit| unit.level);
    if level.is_multiple_of(2) {
        BidiClass::LeftToRight
    } else {
        BidiClass::RightToLeft
    }
}

fn bracket_rule(
    units: &[Unit],
    sequence: &RunSeq,
    classes: &mut [BidiClass],
    embedding: BidiClass,
) {
    let mut stack: Vec<(usize, char)> = Vec::new();
    for (slot, index) in sequence.indices.iter().enumerate() {
        let ch = char_at_unit(units, *index);
        let Some(ch) = ch else { continue };
        if let Some(mate) = opening_bracket(ch) {
            if stack.len() < 63 {
                stack.push((slot, mate));
            }
            continue;
        }
        if let Some(open) = closing_bracket(ch)
            && let Some(pair) = stack.iter().rposition(|(_, mate)| *mate == open)
        {
            let (open_slot, _) = stack[pair];
            stack.truncate(pair);
            assign_bracket_pair(classes, open_slot, slot, embedding);
        }
    }
}

fn assign_bracket_pair(classes: &mut [BidiClass], open: usize, close: usize, embedding: BidiClass) {
    // UAX #9 N0: a strong type in the embedding direction wins; otherwise the
    // opposite strong type inside the brackets sets the pair.
    let matched = if strong_matches(classes, open, close, embedding) {
        embedding
    } else if let Some(opposite) = opposite_inside(classes, open, close, embedding) {
        opposite
    } else {
        return;
    };
    classes[open] = matched;
    classes[close] = matched;
    let mut before = open;
    while before > 0 && classes[before - 1] == BidiClass::NonspacingMark {
        before -= 1;
        classes[before] = matched;
    }
}

fn as_bracket_strong(class: BidiClass) -> Option<BidiClass> {
    match class {
        BidiClass::LeftToRight => Some(BidiClass::LeftToRight),
        BidiClass::RightToLeft | BidiClass::EuropeanNumber | BidiClass::ArabicNumber => {
            Some(BidiClass::RightToLeft)
        }
        _ => None,
    }
}

fn strong_matches(classes: &[BidiClass], open: usize, close: usize, embedding: BidiClass) -> bool {
    classes[open + 1..close]
        .iter()
        .any(|class| as_bracket_strong(*class) == Some(embedding))
}

fn opposite_inside(
    classes: &[BidiClass],
    open: usize,
    close: usize,
    embedding: BidiClass,
) -> Option<BidiClass> {
    let opposite = if embedding == BidiClass::LeftToRight {
        BidiClass::RightToLeft
    } else {
        BidiClass::LeftToRight
    };
    classes[open + 1..close]
        .iter()
        .any(|class| as_bracket_strong(*class) == Some(opposite))
        .then_some(opposite)
}

fn char_at_unit(units: &[Unit], index: usize) -> Option<char> {
    units.get(index).map(|unit| unit.ch)
}

fn opening_bracket(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

fn closing_bracket(ch: char) -> Option<char> {
    match ch {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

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
        // UAX #9 N1: identical neighboring strong types win. N2: otherwise the
        // embedding direction of this level run.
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

fn apply_l1(units: &mut [Unit], base: u8) {
    for unit in units.iter_mut() {
        if unit.original == BidiClass::ParagraphSeparator
            || unit.original == BidiClass::SegmentSeparator
        {
            unit.level = base;
        }
    }
    let mut index = units.len();
    while index > 0 {
        index -= 1;
        let reset = units[index].original == BidiClass::ParagraphSeparator
            || units[index].original == BidiClass::SegmentSeparator
            || index + 1 == units.len();
        if !reset {
            continue;
        }
        let mut cursor = index;
        if units[index].original == BidiClass::ParagraphSeparator
            || units[index].original == BidiClass::SegmentSeparator
        {
            if cursor == 0 {
                continue;
            }
            cursor -= 1;
        }
        loop {
            if !is_l1_whitespace(units[cursor].original) {
                break;
            }
            units[cursor].level = base;
            if cursor == 0 {
                break;
            }
            cursor -= 1;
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
