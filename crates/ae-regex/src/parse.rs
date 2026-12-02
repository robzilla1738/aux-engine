//! ECMA-262 §22.2.2 pattern parser.
//!
//! Annex B.1.4 legacy octal escapes (`\1` … when they are not a backreference,
//! and `\0` …) are accepted only when the `u` flag is clear. Identity escapes
//! of syntax characters follow §22.2.1.

use std::collections::{HashMap, HashSet};

use icu_properties::CodePointSetData;
use icu_properties::props::{IdContinue, IdStart};

use crate::ast::{Anchor, Class, Kind, NamedCapture, Node, Parsed};
use crate::{Flags, RegexError};

struct Parser {
    units: Vec<u32>,
    flags: Flags,
    i: usize,
    /// Total capturing groups in the pattern (a pre-pass, so forward
    /// backreferences resolve). Spec: ECMA-262 §22.2.1.5.
    total_groups: u16,
    /// Next capturing-group index to assign.
    next_group: u16,
    /// Canonical names for every named capture in the pattern, including captures
    /// after a forward named backreference.
    name_indices: HashMap<String, u16>,
    /// Metadata in capture-opening order.
    named_groups: Vec<NamedCapture>,
    /// Names already opened by this parse, used to reject duplicates explicitly.
    seen_names: HashSet<String>,
    next_id: u32,
    has_backref: bool,
}

impl Parser {
    fn new(pattern: &str, flags: Flags) -> Self {
        let units: Vec<u32> = pattern.chars().map(u32::from).collect();
        let prescan = prescan_groups(&units);
        Self {
            units,
            flags,
            i: 0,
            total_groups: prescan.groups,
            next_group: 0,
            name_indices: prescan.names,
            named_groups: Vec::new(),
            seen_names: HashSet::new(),
            next_id: 1,
            has_backref: false,
        }
    }

    fn err(&self, message: impl Into<String>) -> RegexError {
        self.err_at(self.i, message)
    }

    fn err_at(&self, index: usize, message: impl Into<String>) -> RegexError {
        RegexError {
            message: message.into(),
            offset: Some(self.byte_offset_at(index)),
        }
    }

    fn byte_offset_at(&self, index: usize) -> usize {
        // `units` are Unicode scalars from `&str`, so the byte offset is the
        // UTF-8 length of the scalars already consumed.
        self.units[..index.min(self.units.len())]
            .iter()
            .map(|cp| char::from_u32(*cp).map_or(1, char::len_utf8))
            .sum()
    }

    fn peek(&self) -> Option<u32> {
        self.units.get(self.i).copied()
    }

    fn eat(&mut self) -> Option<u32> {
        let cp = self.peek()?;
        self.i += 1;
        Some(cp)
    }

    fn node(&mut self, kind: Kind) -> Node {
        let id = self.next_id;
        self.next_id += 1;
        Node { id, kind }
    }

    fn parse(mut self) -> Result<Parsed, RegexError> {
        let node = self.disjunction()?;
        if self.peek().is_some() {
            return Err(self.err("unparsed trailing pattern"));
        }
        Ok(Parsed {
            node,
            groups: self.total_groups,
            has_backref: self.has_backref,
            named_groups: self.named_groups,
        })
    }

    fn disjunction(&mut self) -> Result<Node, RegexError> {
        let mut alts = vec![self.alternative()?];
        while self.peek() == Some(u32::from('|')) {
            self.eat();
            alts.push(self.alternative()?);
        }
        if alts.len() == 1 {
            let node = alts.pop().ok_or_else(|| self.err("empty alternative"))?;
            return Ok(node);
        }
        Ok(self.node(Kind::Alt(alts)))
    }

    fn alternative(&mut self) -> Result<Node, RegexError> {
        let mut parts = Vec::new();
        while let Some(cp) = self.peek() {
            if cp == u32::from('|') || cp == u32::from(')') {
                break;
            }
            parts.push(self.term()?);
        }
        Ok(concat(self, parts))
    }

    fn term(&mut self) -> Result<Node, RegexError> {
        if let Some(anchor) = self.try_anchor()? {
            return Ok(anchor);
        }
        let atom = self.atom()?;
        self.maybe_quantify(atom)
    }

    fn try_anchor(&mut self) -> Result<Option<Node>, RegexError> {
        match self.peek() {
            Some(cp) if cp == u32::from('^') => {
                self.eat();
                Ok(Some(self.node(Kind::Anchor(Anchor::Start))))
            }
            Some(cp) if cp == u32::from('$') => {
                self.eat();
                Ok(Some(self.node(Kind::Anchor(Anchor::End))))
            }
            Some(cp) if cp == u32::from('\\') => {
                let saved = self.i;
                self.eat();
                match self.peek() {
                    Some(n) if n == u32::from('b') => {
                        self.eat();
                        Ok(Some(self.node(Kind::Anchor(Anchor::WordBoundary))))
                    }
                    Some(n) if n == u32::from('B') => {
                        self.eat();
                        Ok(Some(self.node(Kind::Anchor(Anchor::NonWordBoundary))))
                    }
                    _ => {
                        self.i = saved;
                        Ok(None)
                    }
                }
            }
            _ => Ok(None),
        }
    }

    fn atom(&mut self) -> Result<Node, RegexError> {
        let Some(cp) = self.eat() else {
            return Err(self.err("unexpected end of pattern"));
        };
        if cp == u32::from('.') {
            return Ok(self.node(Kind::Dot));
        }
        if cp == u32::from('\\') {
            return self.escape(false);
        }
        if cp == u32::from('(') {
            return self.group();
        }
        if cp == u32::from('[') {
            return self.class();
        }
        if matches!(
            char::from_u32(cp),
            Some(')' | '*' | '+' | '?' | '{' | '|' | ']')
        ) {
            return Err(self.err(format!(
                "unexpected '{}'",
                char::from_u32(cp).unwrap_or('?')
            )));
        }
        Ok(self.node(Kind::Char(cp)))
    }

    fn group(&mut self) -> Result<Node, RegexError> {
        if self.peek() == Some(u32::from('?')) {
            self.eat();
            return self.ext_group();
        }
        if self.next_group == u16::MAX {
            return Err(self.err("too many capturing groups"));
        }
        self.next_group += 1;
        let index = self.next_group;
        let body = self.disjunction()?;
        self.expect(')')?;
        Ok(self.node(Kind::Capture {
            index,
            name: None,
            body: Box::new(body),
        }))
    }

    fn ext_group(&mut self) -> Result<Node, RegexError> {
        let sig = self.eat();
        match sig.map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
            Some(':') => {
                let body = self.disjunction()?;
                self.expect(')')?;
                Ok(body)
            }
            Some('=') => self.look(true, true),
            Some('!') => self.look(true, false),
            Some('<') => {
                let open = self.i.saturating_sub(1);
                match self.peek().map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
                    Some('=') => {
                        self.eat();
                        self.look(false, true)
                    }
                    Some('!') => {
                        self.eat();
                        self.look(false, false)
                    }
                    _ => self.named_capture(open),
                }
            }
            _ => Err(self.err(
                "unsupported group. Implemented: capturing, named, (?:), (?=), (?!), (?<=), (?<!)",
            )),
        }
    }

    /// Parses the body of a `(?<name>...)` capture after scanning its ECMA-262
    /// §22.2.1 `GroupName`. Duplicate names are rejected explicitly. The current
    /// duplicate-across-disjunctions relaxation is not yet modelled; no duplicate
    /// is silently accepted.
    fn named_capture(&mut self, open: usize) -> Result<Node, RegexError> {
        let scanned = scan_group_name(&self.units, open)
            .map_err(|error| self.err_at(error.index, error.message))?;
        self.i = scanned.end;
        if !self.seen_names.insert(scanned.name.clone()) {
            return Err(self.err_at(
                open,
                format!("duplicate capture group name '{}'", scanned.name),
            ));
        }
        if self.next_group == u16::MAX {
            return Err(self.err("too many capturing groups"));
        }
        self.next_group += 1;
        let index = self.next_group;
        let name = scanned.name;
        self.named_groups.push(NamedCapture {
            index,
            name: name.clone(),
        });
        let body = self.disjunction()?;
        self.expect(')')?;
        Ok(self.node(Kind::Capture {
            index,
            name: Some(name),
            body: Box::new(body),
        }))
    }

    fn look(&mut self, ahead: bool, positive: bool) -> Result<Node, RegexError> {
        let body = self.disjunction()?;
        self.expect(')')?;
        Ok(self.node(Kind::Look {
            ahead,
            positive,
            body: Box::new(body),
        }))
    }

    fn class(&mut self) -> Result<Node, RegexError> {
        let negated = if self.peek() == Some(u32::from('^')) {
            self.eat();
            true
        } else {
            false
        };
        let mut class = Class::empty(negated);
        let mut first = true;
        loop {
            let Some(cp) = self.peek() else {
                return Err(self.err("unterminated character class"));
            };
            if cp == u32::from(']') && !first {
                self.eat();
                break;
            }
            first = false;
            let start = self.class_atom()?;
            if self.peek() == Some(u32::from('-')) {
                let dash = self.i;
                self.eat();
                if self.peek() == Some(u32::from(']')) {
                    match start {
                        ClassAtom::Char(ch) => self.push_class_char(&mut class, ch),
                        ClassAtom::Shorthand(shorthand) => {
                            self.apply_shorthand(&mut class, shorthand)
                        }
                    }
                    self.push_class_char(&mut class, u32::from('-'));
                    continue;
                }
                if let ClassAtom::Shorthand(s) = start {
                    self.apply_shorthand(&mut class, s);
                    self.push_class_char(&mut class, u32::from('-'));
                    let _ = dash;
                    continue;
                }
                let end = self.class_atom()?;
                match (start, end) {
                    (ClassAtom::Char(a), ClassAtom::Char(b)) => {
                        if b < a {
                            return Err(self.err("out-of-order class range"));
                        }
                        self.push_range(&mut class, a, b);
                    }
                    (ClassAtom::Char(a), ClassAtom::Shorthand(shorthand)) => {
                        self.push_class_char(&mut class, a);
                        self.push_class_char(&mut class, u32::from('-'));
                        self.apply_shorthand(&mut class, shorthand);
                    }
                    _ => return Err(self.err("invalid class range")),
                }
            } else {
                match start {
                    ClassAtom::Char(c) => self.push_class_char(&mut class, c),
                    ClassAtom::Shorthand(s) => self.apply_shorthand(&mut class, s),
                }
            }
        }
        Ok(self.node(Kind::Class(class)))
    }

    fn push_class_char(&mut self, class: &mut Class, ch: u32) {
        let ch = crate::text::canonicalize(ch, self.flags);
        class.ranges.push((ch, ch));
    }

    /// Adds the exact canonical image of a finite class range.
    ///
    /// Spec: ECMA-262 §22.2.2.7.1 (`CharacterSetMatcher`) and §22.2.2.9 note 3.
    /// Range endpoints remain significant when the image is built; folding the
    /// endpoints themselves would incorrectly change ranges such as `[E-f]`.
    fn push_range(&mut self, class: &mut Class, a: u32, b: u32) {
        if !self.flags.ignore_case {
            class.ranges.push((a, b));
            return;
        }
        let len = u64::from(b).saturating_add(1).saturating_sub(u64::from(a));
        if len <= 4096 {
            let mut values = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
            let mut cp = a;
            loop {
                values.push(crate::text::canonicalize(cp, self.flags));
                if cp == b {
                    break;
                }
                cp = cp.saturating_add(1);
            }
            values.sort_unstable();
            push_compressed_values(class, values);
            return;
        }

        const UNICODE_BITS: usize = 0x11_0000 / 64;
        let mut bits = vec![0u64; UNICODE_BITS];
        let mut cp = a;
        loop {
            let folded = crate::text::canonicalize(cp, self.flags);
            if folded < 0x11_0000 {
                let word = usize::try_from(folded / 64).unwrap_or(usize::MAX);
                if let Some(cell) = bits.get_mut(word) {
                    *cell |= 1u64 << (folded % 64);
                }
            }
            if cp == b {
                break;
            }
            cp = cp.saturating_add(1);
        }
        let mut values = Vec::new();
        for cp in 0..0x11_0000u32 {
            let word = usize::try_from(cp / 64).unwrap_or(usize::MAX);
            if bits
                .get(word)
                .is_some_and(|cell| cell & (1u64 << (cp % 64)) != 0)
            {
                values.push(cp);
            }
        }
        push_compressed_values(class, values);
    }

    fn class_atom(&mut self) -> Result<ClassAtom, RegexError> {
        let Some(cp) = self.eat() else {
            return Err(self.err("unterminated character class"));
        };
        if cp == u32::from('\\') {
            if let Some(s) = self.shorthand_peek() {
                self.eat();
                return Ok(ClassAtom::Shorthand(s));
            }
            let ch = self.escape_char()?;
            return Ok(ClassAtom::Char(ch));
        }
        Ok(ClassAtom::Char(cp))
    }

    fn shorthand_peek(&self) -> Option<Shorthand> {
        let cp = self.peek()?;
        match char::from_u32(cp) {
            Some('d') => Some(Shorthand::Digit),
            Some('D') => Some(Shorthand::NonDigit),
            Some('w') => Some(Shorthand::Word),
            Some('W') => Some(Shorthand::NonWord),
            Some('s') => Some(Shorthand::Space),
            Some('S') => Some(Shorthand::NonSpace),
            _ => None,
        }
    }

    fn apply_shorthand(&self, class: &mut Class, shorthand: Shorthand) {
        match shorthand {
            Shorthand::Digit => class.digits = true,
            Shorthand::Word => class.word = true,
            Shorthand::Space => class.space = true,
            // Complement shorthands are not a finite range. The matcher treats
            // `(0x110000, marker)` as "not a digit/word/space".
            Shorthand::NonDigit => class.ranges.push((0x11_0000, 1)),
            Shorthand::NonWord => class.ranges.push((0x11_0000, 2)),
            Shorthand::NonSpace => class.ranges.push((0x11_0000, 3)),
        }
    }

    fn escape(&mut self, in_class: bool) -> Result<Node, RegexError> {
        let _ = in_class;
        if let Some(s) = self.shorthand_peek() {
            self.eat();
            let mut class = Class::empty(matches!(
                s,
                Shorthand::NonDigit | Shorthand::NonWord | Shorthand::NonSpace
            ));
            match s {
                Shorthand::Digit | Shorthand::NonDigit => class.digits = true,
                Shorthand::Word | Shorthand::NonWord => class.word = true,
                Shorthand::Space | Shorthand::NonSpace => class.space = true,
            }
            return Ok(self.node(Kind::Class(class)));
        }
        if self.peek().is_some_and(crate::text::is_ascii_digit_cp) {
            return self.backref_or_octal();
        }
        if self.peek() == Some(u32::from('k'))
            && self.units.get(self.i.saturating_add(1)).copied() == Some(u32::from('<'))
        {
            return self.named_backref();
        }
        if self.peek() == Some(u32::from('u')) || self.peek() == Some(u32::from('x')) {
            let ch = self.escape_char()?;
            return Ok(self.node(Kind::Char(ch)));
        }
        let ch = self.escape_char()?;
        Ok(self.node(Kind::Char(ch)))
    }

    /// Parses `\k<name>` using the pattern-wide capture-name prescan, which is
    /// what permits forward named references. Spec: ECMA-262 §22.2.1
    /// (`AtomEscape :: k GroupName`) and §22.2.1.1 (missing-name early error).
    fn named_backref(&mut self) -> Result<Node, RegexError> {
        let open = self.i.saturating_add(1);
        let scanned = scan_group_name(&self.units, open)
            .map_err(|error| self.err_at(error.index, error.message))?;
        self.i = scanned.end;
        let Some(index) = self.name_indices.get(&scanned.name).copied() else {
            return Err(self.err_at(
                open,
                format!("unknown capture group name '{}'", scanned.name),
            ));
        };
        self.has_backref = true;
        Ok(self.node(Kind::BackRef(index)))
    }

    fn backref_or_octal(&mut self) -> Result<Node, RegexError> {
        let start = self.i;
        let mut raw = Vec::new();
        while self.peek().is_some_and(crate::text::is_ascii_digit_cp) && raw.len() < 8 {
            if let Some(cp) = self.eat() {
                raw.push(cp);
            }
        }
        if raw.is_empty() {
            return Err(self.err("bad escape"));
        }
        let mut group = 0u16;
        let mut used = 0usize;
        let mut acc = 0u32;
        for (idx, cp) in raw.iter().copied().enumerate() {
            let digit = cp - u32::from('0');
            acc = acc.saturating_mul(10).saturating_add(digit);
            if acc >= 1
                && u16::try_from(acc)
                    .ok()
                    .is_some_and(|g| g <= self.total_groups)
            {
                group = u16::try_from(acc).unwrap_or(0);
                used = idx + 1;
            } else if self.flags.unicode {
                break;
            }
        }
        if group >= 1 {
            self.i = start + used;
            self.has_backref = true;
            return Ok(self.node(Kind::BackRef(group)));
        }
        if self.flags.unicode {
            self.i = start;
            return Err(self.err("backreference to a missing group"));
        }
        // Annex B.1.4. A leading 8 or 9 is an identity escape. Otherwise take
        // up to three octal digits.
        if raw[0] > u32::from('7') {
            self.i = start + 1;
            return Ok(self.node(Kind::Char(raw[0])));
        }
        let mut octal = 0u32;
        let mut n = 0usize;
        for cp in &raw {
            let digit = cp - u32::from('0');
            if digit > 7 || n == 3 {
                break;
            }
            let next = octal * 8 + digit;
            if next > 0o377 {
                break;
            }
            octal = next;
            n += 1;
        }
        self.i = start + n;
        Ok(self.node(Kind::Char(octal)))
    }

    fn escape_char(&mut self) -> Result<u32, RegexError> {
        let Some(cp) = self.eat() else {
            return Err(self.err("trailing backslash"));
        };
        let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
        let mapped = match ch {
            'f' => Some(0x0c),
            'n' => Some(0x0a),
            'r' => Some(0x0d),
            't' => Some(0x09),
            'v' => Some(0x0b),
            '0' => Some(0),
            'x' => return self.hex_digits(2),
            'u' => {
                if self.peek() == Some(u32::from('{')) {
                    if !self.flags.unicode {
                        return Err(self.err("\\u{...} requires the unicode flag"));
                    }
                    self.eat();
                    let cp = self.hex_run(1, 6)?;
                    self.expect('}')?;
                    if cp > 0x10_ffff {
                        return Err(self.err("code point out of range"));
                    }
                    return Ok(cp);
                }
                return self.hex_digits(4);
            }
            'c' => {
                let Some(ctrl) = self.eat() else {
                    return Err(self.err("bad control escape"));
                };
                return Ok(ctrl & 0x1f);
            }
            _ => None,
        };
        if let Some(v) = mapped {
            return Ok(v);
        }
        Ok(cp)
    }

    fn hex_digits(&mut self, n: usize) -> Result<u32, RegexError> {
        self.hex_run(n, n)
    }

    fn hex_run(&mut self, min: usize, max: usize) -> Result<u32, RegexError> {
        let mut value = 0u32;
        let mut count = 0;
        while count < max {
            let Some(cp) = self.peek() else { break };
            let Some(digit) = hex_val(cp) else { break };
            if count == max {
                break;
            }
            value = value.saturating_mul(16).saturating_add(digit);
            self.eat();
            count += 1;
            if count >= min && count == max {
                break;
            }
        }
        if count < min {
            return Err(self.err("bad hex escape"));
        }
        Ok(value)
    }

    fn expect(&mut self, ch: char) -> Result<(), RegexError> {
        if self.peek() == Some(u32::from(ch)) {
            self.eat();
            return Ok(());
        }
        Err(self.err(format!("expected '{ch}'")))
    }

    fn maybe_quantify(&mut self, body: Node) -> Result<Node, RegexError> {
        let (min, max, saturates) =
            match self.peek().map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
                Some('*') => {
                    self.eat();
                    (0, None, false)
                }
                Some('+') => {
                    self.eat();
                    (1, None, false)
                }
                Some('?') => {
                    self.eat();
                    (0, Some(1), false)
                }
                Some('{') => self.braces()?,
                _ => return Ok(body),
            };
        let lazy = if self.peek() == Some(u32::from('?')) {
            self.eat();
            true
        } else {
            false
        };
        if matches!(
            self.peek().map(|c| char::from_u32(c)),
            Some(Some('*' | '+' | '?' | '{'))
        ) {
            return Err(self.err("nothing to repeat"));
        }
        Ok(self.node(Kind::Repeat {
            body: Box::new(body),
            min,
            max,
            lazy,
            min_saturates: saturates,
        }))
    }

    fn braces(&mut self) -> Result<(u128, Option<u128>, bool), RegexError> {
        self.eat();
        let (min, min_over) = self.dec_quant()?;
        let max = if self.peek() == Some(u32::from(',')) {
            self.eat();
            if self.peek() == Some(u32::from('}')) {
                None
            } else {
                let (max, max_over) = self.dec_quant()?;
                if !max_over && !min_over && max < min {
                    return Err(self.err("quantifier out of order"));
                }
                Some(max)
            }
        } else {
            Some(min)
        };
        self.expect('}')?;
        Ok((min, max, min_over))
    }

    fn dec_quant(&mut self) -> Result<(u128, bool), RegexError> {
        let mut any = false;
        let mut value: u128 = 0;
        let mut overflow = false;
        while let Some(cp) = self.peek() {
            if !crate::text::is_ascii_digit_cp(cp) {
                break;
            }
            any = true;
            let digit = u128::from(cp - u32::from('0'));
            match value
                .checked_mul(10)
                .and_then(|next| next.checked_add(digit))
            {
                Some(next) => value = next,
                None => {
                    overflow = true;
                    value = u128::MAX;
                }
            }
            self.eat();
        }
        if !any {
            return Err(self.err("expected a quantifier number"));
        }
        Ok((value, overflow))
    }
}

enum ClassAtom {
    Char(u32),
    Shorthand(Shorthand),
}

#[derive(Clone, Copy)]
enum Shorthand {
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

fn concat(parser: &mut Parser, mut parts: Vec<Node>) -> Node {
    match parts.len() {
        0 => parser.node(Kind::Empty),
        1 => parts.pop().unwrap_or_else(|| parser.node(Kind::Empty)),
        _ => parser.node(Kind::Concat(parts)),
    }
}

pub(crate) fn parse(pattern: &str, flags: Flags) -> Result<Parsed, RegexError> {
    Parser::new(pattern, flags).parse()
}

/// Capture facts collected before parsing. Forward numeric references need the
/// total capture count and forward named references need the pattern-wide name
/// set (ECMA-262 §22.2.1.1).
struct GroupPrescan {
    groups: u16,
    names: HashMap<String, u16>,
}

/// Scans capture openings without interpreting their bodies. This is lexical
/// rather than a second parse: it only skips escapes and character-class
/// contents so parentheses inside classes are not counted.
fn prescan_groups(units: &[u32]) -> GroupPrescan {
    let mut i = 0;
    let mut groups = 0u16;
    let mut names = HashMap::new();
    let mut in_class = false;
    while i < units.len() {
        let cp = units[i];
        if in_class {
            if cp == u32::from('\\') {
                i = i.saturating_add(2);
            } else {
                if cp == u32::from(']') {
                    in_class = false;
                }
                i = i.saturating_add(1);
            }
            continue;
        }
        if cp == u32::from('\\') {
            i = i.saturating_add(2);
            continue;
        }
        if cp == u32::from('[') {
            in_class = true;
            i = i.saturating_add(1);
            continue;
        }
        if cp != u32::from('(') {
            i = i.saturating_add(1);
            continue;
        }

        let after_open = i.saturating_add(1);
        let mut capturing = units.get(after_open).copied() != Some(u32::from('?'));
        let mut name_open = None;
        if units.get(after_open).copied() == Some(u32::from('?'))
            && units.get(after_open.saturating_add(1)).copied() == Some(u32::from('<'))
        {
            let kind = units.get(after_open.saturating_add(2)).copied();
            if kind != Some(u32::from('=')) && kind != Some(u32::from('!')) {
                capturing = true;
                name_open = Some(after_open.saturating_add(1));
            }
        }
        if capturing {
            groups = groups.saturating_add(1);
            if let Some(open) = name_open
                && let Ok(scanned) = scan_group_name(units, open)
            {
                names.entry(scanned.name).or_insert(groups);
            }
        }
        i = i.saturating_add(1);
    }
    GroupPrescan { groups, names }
}

struct GroupNameScan {
    name: String,
    /// Scalar index just after the closing `>`.
    end: usize,
}

struct GroupNameError {
    /// Scalar index in the pattern.
    index: usize,
    message: &'static str,
}

/// Scans and canonicalizes `GroupName` starting at its `<`.
///
/// Spec: ECMA-262 §22.2.1 (`GroupName`, `RegExpIdentifierName`,
/// `RegExpUnicodeEscapeSequence`), §22.2.1.10-§22.2.1.12
/// (`CapturingGroupName` and identifier code points), and §12.7
/// (`IdentifierStartChar` / `IdentifierPartChar`). The escape production is
/// always the Unicode-mode production, so `\u{...}` and escaped surrogate
/// pairs are valid in capture names in both unicode and BMP patterns.
fn scan_group_name(units: &[u32], open: usize) -> Result<GroupNameScan, GroupNameError> {
    if units.get(open).copied() != Some(u32::from('<')) {
        return Err(GroupNameError {
            index: open,
            message: "expected '<' to start a capture group name",
        });
    }
    let mut i = open.saturating_add(1);
    let mut name = String::new();
    let mut start = true;
    loop {
        let Some(cp) = units.get(i).copied() else {
            return Err(GroupNameError {
                index: i,
                message: "unterminated capture group name",
            });
        };
        if cp == u32::from('>') {
            if name.is_empty() {
                return Err(GroupNameError {
                    index: i,
                    message: "capture group name is empty",
                });
            }
            return Ok(GroupNameScan {
                name,
                end: i.saturating_add(1),
            });
        }
        let (cp, next) = scan_name_code_point(units, i)?;
        let valid = if start {
            is_identifier_start(cp)
        } else {
            is_identifier_part(cp)
        };
        let Some(ch) = char::from_u32(cp) else {
            return Err(GroupNameError {
                index: i,
                message: "surrogate code point is not valid in a capture group name",
            });
        };
        if !valid {
            return Err(GroupNameError {
                index: i,
                message: if start {
                    "invalid capture group name start"
                } else {
                    "invalid capture group name part"
                },
            });
        }
        name.push(ch);
        start = false;
        i = next;
    }
}

fn scan_name_code_point(units: &[u32], index: usize) -> Result<(u32, usize), GroupNameError> {
    let Some(cp) = units.get(index).copied() else {
        return Err(GroupNameError {
            index,
            message: "unterminated capture group name",
        });
    };
    if cp != u32::from('\\') {
        return Ok((cp, index.saturating_add(1)));
    }
    if units.get(index.saturating_add(1)).copied() != Some(u32::from('u')) {
        return Err(GroupNameError {
            index,
            message: "only unicode escapes are valid in capture group names",
        });
    }
    scan_regexp_unicode_escape(units, index)
}

/// Scans `RegExpUnicodeEscapeSequence` with the `+UnicodeMode` parameter. The
/// `index` is the leading reverse solidus.
fn scan_regexp_unicode_escape(units: &[u32], index: usize) -> Result<(u32, usize), GroupNameError> {
    let mut i = index.saturating_add(2); // `\u`
    if units.get(i).copied() == Some(u32::from('{')) {
        i = i.saturating_add(1);
        let mut value = 0u32;
        let mut digits = 0usize;
        while let Some(digit) = units.get(i).copied().and_then(hex_val) {
            value = value
                .checked_mul(16)
                .and_then(|next| next.checked_add(digit))
                .ok_or(GroupNameError {
                    index: i,
                    message: "unicode escape in capture group name is out of range",
                })?;
            if value > 0x10_FFFF {
                return Err(GroupNameError {
                    index: i,
                    message: "unicode escape in capture group name is out of range",
                });
            }
            digits = digits.saturating_add(1);
            i = i.saturating_add(1);
        }
        if digits == 0 {
            return Err(GroupNameError {
                index: i,
                message: "expected hex digits in capture group name escape",
            });
        }
        if units.get(i).copied() != Some(u32::from('}')) {
            return Err(GroupNameError {
                index: i,
                message: "unterminated braced unicode escape in capture group name",
            });
        }
        return Ok((value, i.saturating_add(1)));
    }

    let (first, after_first) = scan_hex4(units, i)?;
    i = after_first;
    if !(0xD800..=0xDBFF).contains(&first) {
        return Ok((first, i));
    }
    // `u HexLeadSurrogate \u HexTrailSurrogate` is one escape sequence in the
    // Unicode-mode grammar used by capture names.
    if units.get(i).copied() == Some(u32::from('\\'))
        && units.get(i.saturating_add(1)).copied() == Some(u32::from('u'))
    {
        let trail_start = i.saturating_add(2);
        if let Ok((trail, after_trail)) = scan_hex4(units, trail_start)
            && (0xDC00..=0xDFFF).contains(&trail)
        {
            let combined = 0x1_0000 + ((first - 0xD800) << 10) + (trail - 0xDC00);
            return Ok((combined, after_trail));
        }
    }
    Ok((first, i))
}

fn scan_hex4(units: &[u32], index: usize) -> Result<(u32, usize), GroupNameError> {
    let mut value = 0u32;
    for offset in 0..4 {
        let at = index.saturating_add(offset);
        let Some(digit) = units.get(at).copied().and_then(hex_val) else {
            return Err(GroupNameError {
                index: at,
                message: "bad unicode escape in capture group name",
            });
        };
        value = value.saturating_mul(16).saturating_add(digit);
    }
    Ok((value, index.saturating_add(4)))
}

fn is_identifier_start(cp: u32) -> bool {
    if cp == u32::from('$') || cp == u32::from('_') {
        return true;
    }
    char::from_u32(cp).is_some_and(|ch| CodePointSetData::new::<IdStart>().contains(ch))
}

fn is_identifier_part(cp: u32) -> bool {
    if cp == u32::from('$') || cp == u32::from('_') || cp == 0x200C || cp == 0x200D {
        return true;
    }
    char::from_u32(cp).is_some_and(|ch| CodePointSetData::new::<IdContinue>().contains(ch))
}

fn push_compressed_values(class: &mut Class, values: Vec<u32>) {
    let mut iter = values.into_iter();
    let Some(mut start) = iter.next() else {
        return;
    };
    let mut end = start;
    for value in iter {
        if value <= end {
            continue;
        }
        if value == end.saturating_add(1) {
            end = value;
        } else {
            class.ranges.push((start, end));
            start = value;
            end = value;
        }
    }
    class.ranges.push((start, end));
}

fn hex_val(cp: u32) -> Option<u32> {
    match char::from_u32(cp) {
        Some(ch) if ch.is_ascii_digit() => Some(u32::from(ch) - u32::from('0')),
        Some(ch) if ('a'..='f').contains(&ch) => Some(u32::from(ch) - u32::from('a') + 10),
        Some(ch) if ('A'..='F').contains(&ch) => Some(u32::from(ch) - u32::from('A') + 10),
        _ => None,
    }
}
