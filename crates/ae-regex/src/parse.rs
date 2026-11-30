//! ECMA-262 §22.2.2 pattern parser.
//!
//! Annex B.1.4 legacy octal escapes (`\1` … when they are not a backreference,
//! and `\0` …) are accepted only when the `u` flag is clear. Identity escapes
//! of syntax characters follow §22.2.2.

use crate::ast::{Anchor, Class, Kind, Node, Parsed};
use crate::{Flags, RegexError};

struct Parser {
    units: Vec<u32>,
    flags: Flags,
    i: usize,
    /// Total capturing groups in the pattern (a pre-pass, so forward
    /// backreferences resolve). Spec: ECMA-262 §22.2.2.10.
    total_groups: u16,
    /// Next capturing-group index to assign.
    next_group: u16,
    next_id: u32,
    has_backref: bool,
}

impl Parser {
    fn new(pattern: &str, flags: Flags) -> Self {
        let units: Vec<u32> = pattern.chars().map(u32::from).collect();
        let total_groups = precount_groups(&units);
        Self {
            units,
            flags,
            i: 0,
            total_groups,
            next_group: 0,
            next_id: 1,
            has_backref: false,
        }
    }

    fn err(&self, message: impl Into<String>) -> RegexError {
        RegexError {
            message: message.into(),
            offset: Some(self.byte_offset()),
        }
    }

    fn byte_offset(&self) -> usize {
        // `units` are Unicode scalars from `&str`, so the byte offset is the
        // UTF-8 length of the scalars already consumed.
        self.units[..self.i.min(self.units.len())]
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
            Some('<') => match self.eat().map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
                Some('=') => self.look(false, true),
                Some('!') => self.look(false, false),
                _ => Err(self.err(
                    "named groups are not implemented; use a capturing group or a lookbehind",
                )),
            },
            _ => Err(self
                .err("unsupported group. Implemented: capturing, (?:), (?=), (?!), (?<=), (?<!)")),
        }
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
        if self.flags.ignore_case {
            let folded = fold_cp(ch);
            class.ranges.push((ch, ch));
            if folded != ch {
                class.ranges.push((folded, folded));
            }
            if let Some(up) = char::from_u32(ch).and_then(|c| {
                let mut upper = c.to_uppercase();
                let first = upper.next()?;
                if upper.next().is_some() {
                    return None;
                }
                Some(u32::from(first))
            }) && up != ch
                && up != fold_cp(ch)
            {
                class.ranges.push((up, up));
            }
        } else {
            class.ranges.push((ch, ch));
        }
    }

    fn push_range(&mut self, class: &mut Class, a: u32, b: u32) {
        class.ranges.push((a, b));
        if self.flags.ignore_case && b.saturating_sub(a) <= 64 {
            let mut cp = a;
            while cp <= b {
                let folded = fold_cp(cp);
                if folded != cp {
                    class.ranges.push((folded, folded));
                }
                if cp == u32::MAX {
                    break;
                }
                cp += 1;
            }
        } else if self.flags.ignore_case {
            class.ranges.push((fold_cp(a), fold_cp(b)));
        }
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
        if self.peek() == Some(u32::from('u')) || self.peek() == Some(u32::from('x')) {
            let ch = self.escape_char()?;
            return Ok(self.node(Kind::Char(ch)));
        }
        let ch = self.escape_char()?;
        Ok(self.node(Kind::Char(ch)))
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

/// Counts capturing groups before parsing so a backreference can name a group
/// that appears later in the pattern (ECMA-262 §22.2.2.1 / §22.2.2.10).
fn precount_groups(units: &[u32]) -> u16 {
    let mut i = 0;
    let mut groups = 0u16;
    let mut in_class = false;
    while i < units.len() {
        let cp = units[i];
        i += 1;
        if in_class {
            if cp == u32::from('\\') {
                i += 1;
            } else if cp == u32::from(']') {
                in_class = false;
            }
            continue;
        }
        if cp == u32::from('\\') {
            i += 1;
            continue;
        }
        if cp == u32::from('[') {
            in_class = true;
            continue;
        }
        if cp == u32::from('(') && units.get(i).copied() != Some(u32::from('?')) {
            groups = groups.saturating_add(1);
        }
    }
    groups
}

pub(crate) fn fold_cp(cp: u32) -> u32 {
    let Some(ch) = char::from_u32(cp) else {
        return cp;
    };
    let mut lower = ch.to_lowercase();
    let Some(first) = lower.next() else {
        return cp;
    };
    if lower.next().is_some() {
        return cp;
    }
    u32::from(first)
}

fn hex_val(cp: u32) -> Option<u32> {
    match char::from_u32(cp) {
        Some(ch) if ch.is_ascii_digit() => Some(u32::from(ch) - u32::from('0')),
        Some(ch) if ('a'..='f').contains(&ch) => Some(u32::from(ch) - u32::from('a') + 10),
        Some(ch) if ('A'..='F').contains(&ch) => Some(u32::from(ch) - u32::from('A') + 10),
        _ => None,
    }
}
