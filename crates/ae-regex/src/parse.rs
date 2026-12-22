//! ECMA-262 §22.2.2 pattern parser.
//!
//! Annex B.1.4 legacy octal escapes (`\1` … when they are not a backreference,
//! and `\0` …) are accepted only when the `u` flag is clear. Identity escapes
//! of syntax characters follow §22.2.1.

use std::collections::{HashMap, HashSet};

use icu_properties::CodePointSetData;
use icu_properties::props::{IdContinue, IdStart};

use crate::ast::{Anchor, Class, Kind, NamedCapture, Node, Parsed};
use crate::classset::ClassSet;
use crate::{Flags, RegexError, check_stack};

struct Parser {
    units: Vec<u32>,
    flags: Flags,
    i: usize,
    /// Total capturing groups in the pattern (a pre-pass, so forward
    /// backreferences resolve). Spec: ECMA-262 §22.2.1.5.
    total_groups: u16,
    /// Next capturing-group index to assign.
    next_group: u16,
    /// Capture indices for every named group in the pattern, in capture order.
    /// A name may occur more than once (disjoint alternatives), so a forward
    /// named backreference resolves to a candidate list.
    name_indices: HashMap<String, Vec<u16>>,
    /// Metadata in capture-opening order.
    named_groups: Vec<NamedCapture>,
    /// Candidate capture indices behind each `\k<name>` slot.
    named_refs: Vec<Vec<u16>>,
    /// Intern table so repeated `\k<name>` references share a slot.
    named_ref_slots: HashMap<String, u16>,
    /// Name sets of the alternatives currently open, innermost last. A name
    /// may repeat across alternatives of one disjunction and must be unique
    /// inside a single alternative (ECMA-262 duplicate named groups).
    alt_names: Vec<HashSet<String>>,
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
            named_refs: Vec::new(),
            named_ref_slots: HashMap::new(),
            alt_names: vec![HashSet::new()],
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
            named_refs: self.named_refs,
        })
    }

    fn disjunction(&mut self) -> Result<Node, RegexError> {
        check_stack()?;
        self.alt_names.push(HashSet::new());
        let mut alts = vec![self.alternative()?];
        let mut branch_names = vec![
            self.alt_names
                .pop()
                .ok_or_else(|| self.err("missing capture-name frame"))?,
        ];
        while self.peek() == Some(u32::from('|')) {
            self.eat();
            self.alt_names.push(HashSet::new());
            alts.push(self.alternative()?);
            branch_names.push(
                self.alt_names
                    .pop()
                    .ok_or_else(|| self.err("missing capture-name frame"))?,
            );
        }
        let mut union = HashSet::new();
        for names in branch_names {
            union.extend(names);
        }
        let Some(parent) = self.alt_names.last_mut() else {
            return Err(RegexError {
                message: "missing capture-name frame".to_owned(),
                offset: None,
            });
        };
        for name in union {
            if !parent.insert(name.clone()) {
                return Err(self.err(format!("duplicate capture group name '{name}'")));
            }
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
            Some(')' | '*' | '+' | '?' | '{' | '}' | '|' | ']')
        ) {
            // Non-unicode braces never error in atom position — they are
            // PatternCharacters exactly like letters (ECMA-262 §B.1.4) — with
            // the exception of a well-formed braced quantifier, which Annex B
            // reserves as the `InvalidBracedQuantifier` early error.
            let lax_brace =
                matches!(char::from_u32(cp), Some('{' | '}')) && !self.flags.unicode_mode();
            if cp == u32::from('{') && lax_brace && self.braced_quantifier_shape() {
                return Err(self.err("nothing to repeat"));
            }
            // Annex B.1.4: a bare `]` is an ExtendedPatternCharacter outside
            // unicode mode. Inside a class the class parser consumes it.
            let legacy_bracket = cp == u32::from(']') && !self.flags.unicode_mode();
            if !lax_brace && !legacy_bracket {
                return Err(self.err(format!(
                    "unexpected '{}'",
                    char::from_u32(cp).unwrap_or('?')
                )));
            }
        }
        Ok(self.node(Kind::Char(cp)))
    }

    /// Whether the tokens at the cursor complete an `InvalidBracedQuantifier`
    /// production (`{n}`, `{n,}`, or `{n,m}`) after its opening brace was
    /// consumed (ECMA-262 §B.1.4).
    fn braced_quantifier_shape(&self) -> bool {
        let mut i = self.i;
        let digit = |cp: Option<&u32>| cp.is_some_and(|c| crate::text::is_ascii_digit_cp(*c));
        if !digit(self.units.get(i)) {
            return false;
        }
        while digit(self.units.get(i)) {
            i += 1;
        }
        match self.units.get(i).copied().map(char::from_u32) {
            Some(Some('}')) => true,
            Some(Some(',')) => {
                i += 1;
                while digit(self.units.get(i)) {
                    i += 1;
                }
                self.units.get(i).copied() == Some(u32::from('}'))
            }
            _ => false,
        }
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

    /// Lookahead scan for regexp-modifier flag lists at the current position
    /// (just after `(?`). Returns `(set, clear)` bitmasks — bit 0 ignoreCase,
    /// bit 1 multiline, bit 2 dotAll — and consumes the flags only when the
    /// scan ends at the `:` of a well-formed modifier group. Anything else
    /// leaves the cursor untouched so the ordinary group arms (and their
    /// errors) apply.
    fn scan_modifier_flags(&mut self) -> Option<(u8, u8)> {
        let start = self.i;
        let bits = |cp: u32| -> Option<u8> {
            match char::from_u32(cp)? {
                'i' => Some(1),
                'm' => Some(2),
                's' => Some(4),
                _ => None,
            }
        };
        let mut set = 0u8;
        let mut clear = 0u8;
        let mut dash_seen = false;
        let mut scan = start;
        loop {
            let cp = *self.units.get(scan)?;
            if cp == u32::from(':') {
                break;
            }
            if cp == u32::from('-') && !dash_seen {
                dash_seen = true;
                scan += 1;
                continue;
            }
            let bit = bits(cp)?;
            scan += 1;
            if dash_seen {
                clear |= bit;
            } else {
                set |= bit;
            }
        }
        // Well-formedness: at least one flag overall, no overlap between the
        // sides, and the `-` may not dangle without cleared flags. Malformed
        // shapes fall through to the generic unsupported-group error.
        if set == 0 && clear == 0 {
            return None;
        }
        if set & clear != 0 {
            return None;
        }

        // Duplicate flags on one side are a syntax error per the proposal,
        // but detecting them needs the pre-merge scan — the bitmask merge
        // above collapses them, so scan once more strictly.
        let mut seen_set = 0u8;
        let mut seen_clear = 0u8;
        let mut in_clear = false;
        let mut pos = start;
        while pos < scan {
            let cp = self.units[pos];
            if cp == u32::from('-') {
                in_clear = true;
                pos += 1;
                continue;
            }
            let bit = bits(cp)?;
            if in_clear {
                if seen_clear & bit != 0 {
                    return None;
                }
                seen_clear |= bit;
            } else {
                if seen_set & bit != 0 {
                    return None;
                }
                seen_set |= bit;
            }
            pos += 1;
        }
        self.i = scan;
        Some((set, clear))
    }

    fn ext_group(&mut self) -> Result<Node, RegexError> {
        // `(?flags:...)` / `(?flags-flags:...)` — regexp modifiers. Only
        // `i`, `m`, `s` may appear, each at most once per side; a flag may
        // not appear on both sides. `(?:` is handled by the ordinary
        // non-capturing arm below, so a modifier group always carries at
        // least one set or cleared flag before its colon.
        if let Some((set, clear)) = self.scan_modifier_flags() {
            self.expect(':')?;
            // The fold-image of a class inside the group is built with the
            // modified flags — scope the parser's own flag set over the body
            // so range expansion and char canonicalization see them.
            let saved = self.flags;
            self.flags.ignore_case = (self.flags.ignore_case || set & 1 != 0) && clear & 1 == 0;
            self.flags.multiline = (self.flags.multiline || set & 2 != 0) && clear & 2 == 0;
            self.flags.dot_all = (self.flags.dot_all || set & 4 != 0) && clear & 4 == 0;
            let body = self.disjunction();
            self.flags = saved;
            let body = body?;
            self.expect(')')?;
            return Ok(self.node(Kind::Modifier {
                set,
                clear,
                body: Box::new(body),
            }));
        }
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
    /// §22.2.1 `GroupName`. The same name may occur in different alternatives.
    fn named_capture(&mut self, open: usize) -> Result<Node, RegexError> {
        let scanned = scan_group_name(&self.units, open)
            .map_err(|error| self.err_at(error.index, error.message))?;
        self.i = scanned.end;
        let Some(frame) = self.alt_names.last_mut() else {
            return Err(RegexError {
                message: "missing capture-name frame".to_owned(),
                offset: None,
            });
        };
        if !frame.insert(scanned.name.clone()) {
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
        if self.flags.unicode_sets {
            return self.class_v();
        }
        let negated = if self.peek() == Some(u32::from('^')) {
            self.eat();
            true
        } else {
            false
        };
        let mut class = Class::empty(negated);
        loop {
            let Some(cp) = self.peek() else {
                return Err(self.err("unterminated character class"));
            };
            // ECMA-262 §22.2.1.1: `ClassRanges` may be empty, so a `]` in the
            // first position closes the class — `[]` matches nothing and `[^]`
            // matches every code unit. A literal `]` needs an escape.
            if cp == u32::from(']') {
                self.eat();
                break;
            }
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
                        ClassAtom::Property(ranges) => self.apply_property(&mut class, &ranges),
                    }
                    self.push_class_char(&mut class, u32::from('-'));
                    continue;
                }
                if let ClassAtom::Shorthand(s) = start {
                    // A shorthand is a set, not the single character a
                    // CharacterRange needs. Annex B.1.4 relaxes this outside
                    // Unicode mode only (ECMA-262 §22.2.2 NonemptyClassRanges).
                    if self.flags.unicode_mode() {
                        return Err(self.err("invalid class range"));
                    }
                    self.apply_shorthand(&mut class, s);
                    self.push_class_char(&mut class, u32::from('-'));
                    let _ = dash;
                    continue;
                }
                if let ClassAtom::Property(ranges) = start {
                    if self.flags.unicode_mode() {
                        return Err(self.err("invalid class range"));
                    }
                    self.apply_property(&mut class, &ranges);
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
                        if self.flags.unicode_mode() {
                            return Err(self.err("invalid class range"));
                        }
                        self.push_class_char(&mut class, a);
                        self.push_class_char(&mut class, u32::from('-'));
                        self.apply_shorthand(&mut class, shorthand);
                    }
                    (ClassAtom::Char(a), ClassAtom::Property(ranges)) => {
                        if self.flags.unicode_mode() {
                            return Err(self.err("invalid class range"));
                        }
                        self.push_class_char(&mut class, a);
                        self.push_class_char(&mut class, u32::from('-'));
                        self.apply_property(&mut class, &ranges);
                    }
                    _ => return Err(self.err("invalid class range")),
                }
            } else {
                match start {
                    ClassAtom::Char(c) => self.push_class_char(&mut class, c),
                    ClassAtom::Shorthand(s) => self.apply_shorthand(&mut class, s),
                    ClassAtom::Property(ranges) => self.apply_property(&mut class, &ranges),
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
            if self.flags.unicode_mode()
                && matches!(self.peek().and_then(char::from_u32), Some('p' | 'P'))
                && self.units.get(self.i + 1).copied() == Some(u32::from('{'))
            {
                // `ClassEscape :: CharacterClassEscape` in Unicode mode
                // (ECMA-262 §22.2.1). Properties of strings are rejected in
                // `u` mode by the property lookup itself.
                let (set, _) = self.unicode_class_escape()?;
                return Ok(ClassAtom::Property(set.ranges));
            }
            if let Some(s) = self.shorthand_peek() {
                self.eat();
                return Ok(ClassAtom::Shorthand(s));
            }
            // Annex B.1.4: classes have no backreferences, so a leading octal
            // digit is always a legacy octal escape in non-unicode patterns —
            // up to three digits with the first-digit width rules — rather
            // than literal digits (which would also corrupt range endpoints).
            if !self.flags.unicode_mode()
                && self
                    .peek()
                    .and_then(char::from_u32)
                    .is_some_and(|d| ('0'..='7').contains(&d))
            {
                return Ok(ClassAtom::Char(self.octal_escape()?));
            }
            if self.flags.unicode_mode() && self.peek() == Some(u32::from('-')) {
                // `ClassEscape[+UnicodeMode] :: -` (ECMA-262 §22.2.1).
                self.eat();
                return Ok(ClassAtom::Char(u32::from('-')));
            }
            let ch = self.escape_char(true)?;
            return Ok(ClassAtom::Char(ch));
        }
        Ok(ClassAtom::Char(cp))
    }

    /// Merges the canonical image of a property range list into a legacy
    /// (`u`-mode) class, using the same endpoint-significant canonicalization
    /// as finite class ranges.
    fn apply_property(&mut self, class: &mut Class, ranges: &[(u32, u32)]) {
        for &(first, last) in ranges {
            self.push_range(class, first, last);
        }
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

    // ===== `v` (unicodeSets) class set expressions =====
    //
    // Spec: ECMA-262 §22.2.1 (`ClassContents[+UnicodeSetsMode]`,
    // `ClassSetExpression`, `ClassUnion`, `ClassIntersection`,
    // `ClassSubtraction`, `ClassSetRange`, `ClassSetOperand`, `NestedClass`,
    // `ClassStringDisjunction`, `ClassSetCharacter`) and §22.2.2
    // (`CompileToCharSet`). Union, intersection, and subtraction are mutually
    // exclusive at one level; operands of `&&`/`--` are single operands, never
    // ranges or unions, so mixing forms such as `[a-b&&c]` or `[ab&&c]` is a
    // syntax error.

    /// Parses a `[...]` character class when the `v` flag is set. The opening
    /// bracket has been consumed.
    fn class_v(&mut self) -> Result<Node, RegexError> {
        let negated = if self.peek() == Some(u32::from('^')) {
            self.eat();
            true
        } else {
            false
        };
        let (set, may_contain_strings) = if self.peek() == Some(u32::from(']')) {
            // `ClassContents :: [empty]` — `[]` matches nothing, `[^]` everything.
            (ClassSet::new(), false)
        } else {
            self.class_set_expression()?
        };
        if self.peek() != Some(u32::from(']')) {
            return Err(self.err("unterminated character class"));
        }
        self.eat();
        let set = if negated {
            // ECMA-262 §22.2.1.1: a negated class whose contents may contain
            // strings is an early error.
            if may_contain_strings {
                return Err(self.err("negated class may not contain strings"));
            }
            set.complement()
        } else {
            set
        };
        Ok(self.class_set_node(set))
    }

    /// Parses a `ClassSetExpression`, stopping before the closing `]` of the
    /// enclosing class. Returns the compiled set and the syntactic
    /// `MayContainStrings` fact (ECMA-262 §22.2.1.1).
    fn class_set_expression(&mut self) -> Result<(ClassSet, bool), RegexError> {
        let first = self.class_set_item()?;
        if let Some(operator) = self.peek_set_operator() {
            if first.is_range {
                return Err(self.err("invalid set operation: a range is not an operand"));
            }
            return self.class_set_operation(first, operator);
        }
        let mut set = first.set;
        let mut may = first.may_contain_strings;
        loop {
            if self.peek().is_none() || self.peek() == Some(u32::from(']')) {
                break;
            }
            if self.peek_set_operator().is_some() {
                return Err(
                    self.err("invalid set operation: union operands cannot mix with && or --")
                );
            }
            let item = self.class_set_item()?;
            set = set.union(&item.set);
            may = may || item.may_contain_strings;
        }
        Ok((set, may))
    }

    /// Parses a left-associative chain of intersections or subtractions. The
    /// two operators may not mix at one level (ECMA-262 §22.2.1 grammar).
    fn class_set_operation(
        &mut self,
        first: ClassSetItem,
        operator: u32,
    ) -> Result<(ClassSet, bool), RegexError> {
        let mut set = first.set;
        let mut may = first.may_contain_strings;
        loop {
            // `ClassIntersection :: ClassSetOperand && [lookahead != &] ClassSetOperand`.
            self.eat();
            self.eat();
            if operator == u32::from('&') && self.peek() == Some(u32::from('&')) {
                return Err(self.err("invalid set operation"));
            }
            let (operand, operand_may) = self.class_set_operand()?;
            if operator == u32::from('&') {
                set = set.intersection(&operand);
                // `MayContainStrings` of an intersection is true only when both
                // operands may contain strings.
                may = may && operand_may;
            } else {
                set = set.subtraction(&operand);
                // `MayContainStrings` of a subtraction is inherited from the left.
            }
            match self.peek_set_operator() {
                Some(next) if next == operator => {}
                Some(_) => {
                    return Err(self.err("invalid set operation: cannot mix && and --"));
                }
                None => break,
            }
        }
        if self.peek().is_some_and(|cp| cp != u32::from(']')) {
            return Err(self.err("invalid set operation: expected an operator or ']'"));
        }
        Ok((set, may))
    }

    /// `&&` or `--` at the current position, without consuming anything.
    fn peek_set_operator(&self) -> Option<u32> {
        let cp = self.peek()?;
        if cp != u32::from('&') && cp != u32::from('-') {
            return None;
        }
        if self.units.get(self.i + 1).copied() == Some(cp) {
            Some(cp)
        } else {
            None
        }
    }

    /// Parses one union item: either a `ClassSetRange` or a `ClassSetOperand`.
    fn class_set_item(&mut self) -> Result<ClassSetItem, RegexError> {
        if self.at_operand_start() {
            let (set, may) = self.class_set_operand()?;
            return Ok(ClassSetItem {
                set,
                may_contain_strings: may,
                is_range: false,
            });
        }
        let first = self.class_set_character()?;
        if self.peek() == Some(u32::from('-')) {
            let after = self.units.get(self.i + 1).copied();
            let after2 = self.units.get(self.i + 2).copied();
            if after == Some(u32::from('-')) {
                // `--` starts a subtraction; the character is a lone operand.
                return Ok(ClassSetItem {
                    set: ClassSet::singleton(first, self.flags),
                    may_contain_strings: false,
                    is_range: false,
                });
            }
            if after.is_none() || after == Some(u32::from(']')) {
                return Err(self.err("invalid character in character class"));
            }
            self.eat();
            if after == Some(u32::from('\\'))
                && after2.is_some_and(|cp| {
                    matches!(
                        char::from_u32(cp),
                        Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P' | 'q')
                    )
                })
            {
                return Err(
                    self.err("invalid character in character class range: expected a character")
                );
            }
            let last = self.class_set_character()?;
            if last < first {
                // ECMA-262 §22.2.1.1: `ClassSetRange` endpoints out of order.
                return Err(self.err("range out of order in character class"));
            }
            return Ok(ClassSetItem {
                set: ClassSet::range(first, last, self.flags),
                may_contain_strings: false,
                is_range: true,
            });
        }
        Ok(ClassSetItem {
            set: ClassSet::singleton(first, self.flags),
            may_contain_strings: false,
            is_range: false,
        })
    }

    /// True when the current position starts a non-character operand: a nested
    /// class, a string disjunction, or a character class escape.
    fn at_operand_start(&self) -> bool {
        match self.peek() {
            Some(cp) if cp == u32::from('[') => true,
            Some(cp) if cp == u32::from('\\') => {
                matches!(
                    self.units.get(self.i + 1).copied().and_then(char::from_u32),
                    Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P')
                ) || (self.units.get(self.i + 1).copied() == Some(u32::from('q'))
                    && self.units.get(self.i + 2).copied() == Some(u32::from('{')))
            }
            _ => false,
        }
    }

    /// Parses one `ClassSetOperand` (never a range).
    fn class_set_operand(&mut self) -> Result<(ClassSet, bool), RegexError> {
        match self.peek() {
            Some(cp) if cp == u32::from('[') => self.nested_class_v(),
            Some(cp) if cp == u32::from('\\') => {
                let next = self.units.get(self.i + 1).copied();
                if next == Some(u32::from('q'))
                    && self.units.get(self.i + 2).copied() == Some(u32::from('{'))
                {
                    return self.string_disjunction();
                }
                if next.is_some_and(|cp| {
                    matches!(
                        char::from_u32(cp),
                        Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P')
                    )
                }) {
                    self.eat();
                    return self.unicode_class_escape();
                }
                let ch = self.class_set_character()?;
                Ok((ClassSet::singleton(ch, self.flags), false))
            }
            _ => {
                let ch = self.class_set_character()?;
                Ok((ClassSet::singleton(ch, self.flags), false))
            }
        }
    }

    /// Parses a `NestedClass`: `[...]`, `[^...]`, with the same grammar as an
    /// outer `v`-mode class. Spec: ECMA-262 §22.2.1 (`NestedClass`).
    fn nested_class_v(&mut self) -> Result<(ClassSet, bool), RegexError> {
        check_stack()?;
        self.expect('[')?;
        let negated = if self.peek() == Some(u32::from('^')) {
            self.eat();
            true
        } else {
            false
        };
        let (set, may) = if self.peek() == Some(u32::from(']')) {
            (ClassSet::new(), false)
        } else {
            self.class_set_expression()?
        };
        if self.peek() != Some(u32::from(']')) {
            return Err(self.err("unterminated nested character class"));
        }
        self.eat();
        if negated {
            // ECMA-262 §22.2.1.1: `NestedClass :: [^ ClassContents ]` is an
            // early error when the contents may contain strings.
            if may {
                return Err(self.err("negated class may not contain strings"));
            }
            Ok((set.complement(), false))
        } else {
            Ok((set, may))
        }
    }

    /// Parses `\q{...}` after the reverse solidus has been seen but not
    /// consumed. Spec: ECMA-262 §22.2.1 (`ClassStringDisjunction`). Empty
    /// alternatives are legal and contribute the empty string.
    fn string_disjunction(&mut self) -> Result<(ClassSet, bool), RegexError> {
        self.expect('\\')?;
        self.expect('q')?;
        self.expect('{')?;
        let mut set = ClassSet::new();
        let mut may = false;
        let mut current: Vec<u32> = Vec::new();
        let mut alternatives: Vec<Vec<u32>> = Vec::new();
        loop {
            let Some(cp) = self.peek() else {
                return Err(self.err("unterminated string disjunction"));
            };
            if cp == u32::from('}') {
                self.eat();
                alternatives.push(std::mem::take(&mut current));
                break;
            }
            if cp == u32::from('|') {
                self.eat();
                alternatives.push(std::mem::take(&mut current));
                continue;
            }
            let ch = self.class_set_character()?;
            current.push(ch);
        }
        for alternative in &alternatives {
            // `MayContainStrings` of a ClassString is true unless it is exactly
            // one character long.
            if alternative.len() != 1 {
                may = true;
            }
            set = set.union(&ClassSet::string(alternative, self.flags));
        }
        Ok((set, may))
    }

    /// Parses one `ClassSetCharacter`.
    ///
    /// Spec: ECMA-262 §22.2.1 — unescaped characters may not be
    /// `ClassSetSyntaxCharacter`s `( ) [ ] { } / - \ |`, and no character may
    /// start either half of a `ClassSetReservedDoublePunctuator`. Reverse
    /// solidus introduces a `CharacterEscape[+UnicodeMode]`, an escaped
    /// `ClassSetReservedPunctuator`, or `\b` (backspace).
    fn class_set_character(&mut self) -> Result<u32, RegexError> {
        let Some(cp) = self.peek() else {
            return Err(self.err("unterminated character class"));
        };
        if cp == u32::from('\\') {
            self.eat();
            let Some(next) = self.peek() else {
                return Err(self.err("trailing backslash in character class"));
            };
            if matches!(
                char::from_u32(next),
                Some(
                    '&' | '-'
                        | '!'
                        | '#'
                        | '%'
                        | ','
                        | ':'
                        | ';'
                        | '<'
                        | '='
                        | '>'
                        | '@'
                        | '`'
                        | '~'
                )
            ) {
                self.eat();
                return Ok(next);
            }
            return self.escape_char(true);
        }
        if matches!(
            char::from_u32(cp),
            Some('(' | ')' | '[' | ']' | '{' | '}' | '/' | '-' | '|')
        ) {
            return Err(self.err("invalid character in character class"));
        }
        let next = self.units.get(self.i + 1).copied();
        if next == Some(cp)
            && matches!(
                char::from_u32(cp),
                Some(
                    '&' | '!'
                        | '#'
                        | '$'
                        | '%'
                        | '*'
                        | '+'
                        | ','
                        | '.'
                        | ':'
                        | ';'
                        | '<'
                        | '='
                        | '>'
                        | '?'
                        | '@'
                        | '^'
                        | '`'
                        | '~'
                )
            )
        {
            return Err(self.err("invalid doubled punctuator in character class"));
        }
        self.eat();
        Ok(cp)
    }

    /// `CompileToCharSet` of a `CharacterClassEscape` in Unicode mode. The
    /// reverse solidus has been consumed; the escape letter is current.
    /// Returns the set and its syntactic `MayContainStrings` fact.
    ///
    /// Spec: ECMA-262 §22.2.2 (`CharacterClassEscape`). `\w` is
    /// `MaybeSimpleCaseFolding(WordCharacters)`: the non-ASCII extras of
    /// `WordCharacters` all simple-case-fold into the ASCII word characters,
    /// so the folded set is exactly the ASCII word characters in every flag
    /// configuration. `\P` may not name a property of strings (§22.2.1.1).
    fn unicode_class_escape(&mut self) -> Result<(ClassSet, bool), RegexError> {
        let Some(cp) = self.eat() else {
            return Err(self.err("trailing backslash"));
        };
        let ch = char::from_u32(cp);
        let shorthand = match ch {
            Some('d' | 'D') => Some((digit_prop(), matches!(ch, Some('D')))),
            Some('s' | 'S') => Some((space_prop(), matches!(ch, Some('S')))),
            Some('w' | 'W') => Some((word_prop(), matches!(ch, Some('W')))),
            Some('p' | 'P') => None,
            _ => return Err(self.err("invalid character class escape")),
        };
        if let Some((base, negated)) = shorthand {
            let set = ClassSet::property(&base, self.flags);
            let set = if negated { set.complement() } else { set };
            return Ok((set, false));
        }
        self.expect('{')?;
        let expression = self.property_expression()?;
        self.expect('}')?;
        if cp == u32::from('P') {
            if expression.is_string_property {
                return Err(self.err("\\P may not name a property of strings"));
            }
            return Ok((ClassSet::property_negated(&expression, self.flags), false));
        }
        let set = ClassSet::property(&expression, self.flags);
        Ok((set, expression.is_string_property))
    }

    /// Parses a `UnicodePropertyValueExpression` body (between `\p{` and `}`).
    ///
    /// Spec: ECMA-262 §22.2.1 — names are ASCII letters and `_`; values may
    /// also contain digits.
    fn property_expression(&mut self) -> Result<crate::props::PropertySet, RegexError> {
        let start = self.i;
        while self.peek().is_some_and(|cp| {
            char::from_u32(cp).is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        }) {
            self.eat();
        }
        if self.i == start {
            return Err(self.err("expected a unicode property name"));
        }
        let name: String = self.units[start..self.i]
            .iter()
            .filter_map(|cp| char::from_u32(*cp))
            .collect();
        if self.peek() == Some(u32::from('=')) {
            self.eat();
            let value_start = self.i;
            while self.peek().is_some_and(|cp| {
                char::from_u32(cp).is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            }) {
                self.eat();
            }
            if self.i == value_start {
                return Err(self.err("expected a unicode property value"));
            }
            let value: String = self.units[value_start..self.i]
                .iter()
                .filter_map(|cp| char::from_u32(*cp))
                .collect();
            return crate::props::name_value_property(&name, &value)
                .map_err(|message| self.err_at(start, message));
        }
        crate::props::lone_property(&name, self.flags.unicode_sets)
            .map_err(|message| self.err_at(start, message))
    }

    /// Lowers a compiled `ClassSet` into AST nodes.
    ///
    /// Spec: ECMA-262 §22.2.2.7 (`CompileAtom` for `CharacterClass`) and the
    /// matching `AtomEscape :: CharacterClassEscape` step: sequences of two or
    /// more code points are matched longest-first, each as a sequence of
    /// per-character matchers; then one matcher for all single characters;
    /// then the empty matcher when the set contains the empty sequence. The
    /// prioritized alternation built here is exactly that construction, so
    /// both engines (NFA and backtracker) inherit the specified ordering,
    /// capture, and backtracking behavior without engine-level changes.
    fn class_set_node(&mut self, set: ClassSet) -> Node {
        let has_strings = !set.strings.is_empty();
        if !has_strings {
            let mut class = Class::empty(false);
            class.ranges = set.ranges;
            return self.node(Kind::Class(class));
        }
        let mut multi: Vec<&Vec<u32>> = set.strings.iter().filter(|s| s.len() > 1).collect();
        multi.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let has_empty = set.strings.iter().any(|s| s.is_empty());
        let mut branches: Vec<Node> = Vec::new();
        for sequence in multi {
            let chars: Vec<Node> = sequence
                .iter()
                .map(|&cp| self.node(Kind::Char(cp)))
                .collect();
            branches.push(concat(self, chars));
        }
        if !set.ranges.is_empty() {
            let mut class = Class::empty(false);
            class.ranges = set.ranges;
            branches.push(self.node(Kind::Class(class)));
        }
        if has_empty {
            branches.push(self.node(Kind::Empty));
        }
        match branches.len() {
            0 => {
                let class = Class::empty(false);
                self.node(Kind::Class(class))
            }
            1 => branches.pop().unwrap_or_else(|| self.node(Kind::Empty)),
            _ => self.node(Kind::Alt(branches)),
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
        if self.flags.unicode_mode()
            && matches!(self.peek().and_then(char::from_u32), Some('p' | 'P'))
            && self.units.get(self.i + 1).copied() == Some(u32::from('{'))
        {
            // `AtomEscape :: CharacterClassEscape` in Unicode mode. In `v` mode a
            // property of strings lowers to the specified longest-first
            // alternation of sequence matchers (ECMA-262 §22.2.2.7).
            let (set, _) = self.unicode_class_escape()?;
            return Ok(self.class_set_node(set));
        }
        if self.peek().is_some_and(crate::text::is_ascii_digit_cp) {
            return self.backref_or_octal();
        }
        if self.peek() == Some(u32::from('k'))
            && !self.name_indices.is_empty()
            && self.units.get(self.i.saturating_add(1)).copied() != Some(u32::from('<'))
        {
            // A pattern that declares any GroupName may not contain a bare
            // `\k`: the reference production is `\k<name>` in that case
            // (ECMA-262 §B.1.4, named backreference early errors).
            return Err(self.err("invalid named capture referenced"));
        }
        if self.peek() == Some(u32::from('k'))
            && self.units.get(self.i.saturating_add(1)).copied() == Some(u32::from('<'))
        {
            // ECMA-262 B.1.4 — in non-unicode mode `\k<name>` is a named
            // reference only when the pattern actually declares that group;
            // otherwise the whole form degrades to literal characters.
            // The reference production exists in non-unicode mode only when
            // the pattern declares at least one named group; an undeclared
            // name in such a pattern is an early error, while the whole form
            // degrades to literal characters when no named groups exist at all.
            if self.flags.unicode_mode() || !self.name_indices.is_empty() {
                return self.named_backref();
            }
        }
        if self.peek() == Some(u32::from('u')) || self.peek() == Some(u32::from('x')) {
            let ch = self.escape_char(false)?;
            return Ok(self.node(Kind::Char(ch)));
        }
        let ch = self.escape_char(false)?;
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
        let Some(indices) = self.name_indices.get(&scanned.name).cloned() else {
            return Err(self.err_at(
                open,
                format!("unknown capture group name '{}'", scanned.name),
            ));
        };
        let slot = if let Some(slot) = self.named_ref_slots.get(&scanned.name) {
            *slot
        } else {
            let slot = u16::try_from(self.named_refs.len())
                .map_err(|_| self.err("too many named backreferences"))?;
            self.named_refs.push(indices);
            self.named_ref_slots.insert(scanned.name, slot);
            slot
        };
        self.has_backref = true;
        Ok(self.node(Kind::NamedBackRef(slot)))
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
            } else if self.flags.unicode_mode() {
                break;
            }
        }
        if group >= 1 {
            self.i = start + used;
            self.has_backref = true;
            return Ok(self.node(Kind::BackRef(group)));
        }
        if self.flags.unicode_mode() {
            // `\0` not followed by a decimal digit is the NUL character
            // escape in Unicode mode; a longer run has no production at all
            // (ECMA-262 §22.2.1 CharacterEscape / DecimalEscape).
            if raw[0] == u32::from('0') && raw.len() == 1 {
                return Ok(self.node(Kind::Char(0)));
            }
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

    /// Parses a `CharacterEscape` after the reverse solidus.
    ///
    /// Spec: ECMA-262 §22.2.1. In Unicode mode (`u` or `v`) the strict
    /// productions apply: `\\c` requires an ASCII letter, `\\0` may not be
    /// followed by a decimal digit, an identity escape is only a syntax
    /// character or `/`, and `\\u` is the `+UnicodeMode`
    /// `RegExpUnicodeEscapeSequence` — a lead surrogate followed by
    /// `\\u` + trail surrogate forms one code point. `\\b` is the backspace
    /// character inside classes (it is an assertion outside them, handled
    /// before this point).
    /// Annex B.1.4 `LegacyOctalEscapeSequence`: the first digit width
    /// controls how many further octal digits join — `0`-`3` take up to two
    /// more, `4`-`7` up to one — keeping every value within `0377`.
    fn octal_escape(&mut self) -> Result<u32, RegexError> {
        let Some(first) = self.eat().and_then(char::from_u32) else {
            return Err(self.err("trailing backslash"));
        };
        let mut value = first.to_digit(8).unwrap_or(0);
        let width = if first <= '3' { 2 } else { 1 };
        for _ in 0..width {
            let Some(digit) = self.peek().and_then(char::from_u32) else {
                break;
            };
            let Some(d) = digit.to_digit(8) else {
                break;
            };
            self.eat();
            value = value * 8 + d;
        }
        Ok(value)
    }

    fn escape_char(&mut self, in_class: bool) -> Result<u32, RegexError> {
        let escape_start = self.i;
        let Some(cp) = self.eat() else {
            return Err(self.err("trailing backslash"));
        };
        let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
        let unicode = self.flags.unicode_mode();
        let mapped = match ch {
            'f' => Some(0x0c),
            'n' => Some(0x0a),
            'r' => Some(0x0d),
            't' => Some(0x09),
            'v' => Some(0x0b),
            'b' => Some(0x08),
            '0' => {
                if unicode && self.peek().is_some_and(crate::text::is_ascii_digit_cp) {
                    return Err(self.err("invalid decimal escape after \\0"));
                }
                Some(0)
            }
            'x' => {
                // ECMA-262 B.1.2 — in non-unicode mode a malformed hex escape
                // degrades to the literal character rather than an error.
                if !unicode {
                    let save = self.i;
                    if let Ok(v) = self.hex_digits(2) {
                        return Ok(v);
                    }
                    self.i = save;
                    return Ok(cp);
                }
                return self.hex_digits(2);
            }
            'u' => {
                if self.peek() == Some(u32::from('{')) {
                    if !unicode {
                        return Err(self.err("\\u{...} requires a unicode flag"));
                    }
                    self.eat();
                    // Any number of hexadecimal digits is allowed as long as
                    // the value fits a Unicode code point; leading zeros are
                    // not limited to the six significant digits.
                    let mut cp = 0u32;
                    let mut any = false;
                    while let Some(digit) = self.peek().and_then(hex_val) {
                        any = true;
                        if cp <= 0x10_ffff {
                            cp = cp.saturating_mul(16).saturating_add(digit);
                        }
                        self.eat();
                    }
                    if !any {
                        return Err(self.err("bad hex escape"));
                    }
                    self.expect('}')?;
                    if cp > 0x10_ffff {
                        return Err(self.err("code point out of range"));
                    }
                    return Ok(cp);
                }
                if !unicode {
                    let save = self.i;
                    if let Ok(v) = self.unicode_escape_sequence(false) {
                        return Ok(v);
                    }
                    self.i = save;
                    return Ok(cp);
                }
                return self.unicode_escape_sequence(unicode);
            }
            'c' => {
                // Annex B.1.4: the control escape takes ASCII letters
                // everywhere, and digits or the underscore inside character
                // classes — every other follower (or none) degrades the
                // sequence to a literal backslash followed by the letter `c`
                // re-read as ordinary input. Unicode mode keeps the strict
                // letter requirement.
                let follower = self.peek().and_then(char::from_u32);
                let letter = follower.is_some_and(|c| c.is_ascii_alphabetic());
                // Annex B's digit/underscore extension inside a class does not
                // apply in Unicode mode (ECMA-262 §B.1.4 vs §22.2.1.1).
                let class_ext = !unicode
                    && in_class
                    && follower.is_some_and(|c| c.is_ascii_digit() || c == '_');
                if !letter && !class_ext {
                    if unicode {
                        return Err(self.err("invalid unicode escape: \\c requires a letter"));
                    }
                    self.i = escape_start;
                    return Ok(u32::from('\\'));
                }
                self.eat();
                let Some(ctrl) = follower.map(|c| u32::from(c)) else {
                    return Err(self.err("bad control escape"));
                };
                return Ok(ctrl & 0x1f);
            }
            _ => None,
        };
        if let Some(v) = mapped {
            return Ok(v);
        }
        if unicode {
            // `IdentityEscape[+UnicodeMode] :: SyntaxCharacter | /`.
            let valid = matches!(
                char::from_u32(cp),
                Some(
                    '^' | '$'
                        | '\\'
                        | '.'
                        | '*'
                        | '+'
                        | '?'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '|'
                        | '/'
                )
            );
            if !valid {
                return Err(self.err("invalid escape"));
            }
        }
        Ok(cp)
    }

    /// Parses the `u` escape body of a `RegExpUnicodeEscapeSequence` (the `u`
    /// has been consumed). In Unicode mode a lead surrogate pairs with an
    /// immediately following `\\u` trail surrogate into one code point
    /// (ECMA-262 §22.2.1).
    fn unicode_escape_sequence(&mut self, unicode: bool) -> Result<u32, RegexError> {
        let first = self.hex_digits(4)?;
        if !unicode || !(0xD800..=0xDBFF).contains(&first) {
            return Ok(first);
        }
        if self.peek() == Some(u32::from('\\'))
            && self.units.get(self.i + 1).copied() == Some(u32::from('u'))
        {
            let saved = self.i;
            self.eat();
            self.eat();
            if let Ok(trail) = self.hex_digits(4) {
                if (0xDC00..=0xDFFF).contains(&trail) {
                    return Ok(0x1_0000 + ((first - 0xD800) << 10) + (trail - 0xDC00));
                }
            }
            self.i = saved;
        }
        Ok(first)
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
                Some('{') => {
                    // Annex B.1.4 leniency: in non-unicode patterns a brace
                    // that cannot open a quantifier is simply the next
                    // literal — `a{` and `a{x` match the brace verbatim.
                    let digit_follows = self
                        .units
                        .get(self.i + 1)
                        .copied()
                        .is_some_and(crate::text::is_ascii_digit_cp);
                    if !digit_follows && !self.flags.unicode_mode() {
                        return Ok(body);
                    }
                    self.braces()?
                }
                _ => return Ok(body),
            };
        // `QuantifiableAssertion` is a lookahead in annex-B patterns only: in
        // Unicode mode no assertion is quantifiable, and a lookbehind never is
        // (ECMA-262 §22.2.1 Term, §B.1.4).
        if let Kind::Look { ahead, .. } = &body.kind
            && (self.flags.unicode_mode() || !ahead)
        {
            return Err(self.err("nothing to repeat"));
        }
        let lazy = if self.peek() == Some(u32::from('?')) {
            self.eat();
            true
        } else {
            false
        };
        // A second quantifier after the first is an early error — but in
        // non-unicode patterns a brace only counts as a quantifier when it
        // actually opens one, exactly like the initial scan above.
        let double_simple = matches!(
            self.peek().map(|c| char::from_u32(c)),
            Some(Some('*' | '+' | '?'))
        );
        let double_brace = self.peek() == Some(u32::from('{'))
            && (self.flags.unicode_mode()
                || self
                    .units
                    .get(self.i + 1)
                    .copied()
                    .is_some_and(crate::text::is_ascii_digit_cp));
        if double_simple || double_brace {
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
    /// Ranges contributed by a Unicode property escape in Unicode mode.
    Property(Vec<(u32, u32)>),
}

/// One parsed union item of a `v`-mode class set expression.
struct ClassSetItem {
    set: ClassSet,
    may_contain_strings: bool,
    is_range: bool,
}

/// The ASCII digits, as in `CharacterClassEscape :: d` (ECMA-262 §22.2.2).
fn digit_set() -> Vec<(u32, u32)> {
    vec![(0x30, 0x39)]
}

/// White space and line terminators, as in `CharacterClassEscape :: s`.
fn space_set() -> Vec<(u32, u32)> {
    vec![
        (0x09, 0x0D),
        (0x20, 0x20),
        (0xA0, 0xA0),
        (0x1680, 0x1680),
        (0x2000, 0x200A),
        (0x2028, 0x2029),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
        (0xFEFF, 0xFEFF),
    ]
}

/// The ASCII word characters, as in `WordCharacters` before the case-folding
/// closure (ECMA-262 §22.2.2.9.3).
fn word_set() -> Vec<(u32, u32)> {
    vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)]
}

fn digit_prop() -> crate::props::PropertySet {
    crate::props::PropertySet {
        ranges: digit_set(),
        strings: Vec::new(),
        is_string_property: false,
    }
}

fn space_prop() -> crate::props::PropertySet {
    crate::props::PropertySet {
        ranges: space_set(),
        strings: Vec::new(),
        is_string_property: false,
    }
}

fn word_prop() -> crate::props::PropertySet {
    crate::props::PropertySet {
        ranges: word_set(),
        strings: Vec::new(),
        is_string_property: false,
    }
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
    /// Every capture index per name, in capture-opening order.
    names: HashMap<String, Vec<u16>>,
}

/// Scans capture openings without interpreting their bodies. This is lexical
/// rather than a second parse: it only skips escapes and character-class
/// contents so parentheses inside classes are not counted.
fn prescan_groups(units: &[u32]) -> GroupPrescan {
    let mut i = 0;
    let mut groups = 0u16;
    let mut names: HashMap<String, Vec<u16>> = HashMap::new();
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
                names.entry(scanned.name).or_default().push(groups);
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
    // ICU4X 2.4 data assigns code points that Unicode 17.0.0 leaves
    // unassigned; `\p{ID_Start}` and capture group names must agree.
    !crate::unicode17::is_unassigned(cp)
        && char::from_u32(cp).is_some_and(|ch| CodePointSetData::new::<IdStart>().contains(ch))
}

fn is_identifier_part(cp: u32) -> bool {
    if cp == u32::from('$') || cp == u32::from('_') || cp == 0x200C || cp == 0x200D {
        return true;
    }
    !crate::unicode17::is_unassigned(cp)
        && char::from_u32(cp).is_some_and(|ch| CodePointSetData::new::<IdContinue>().contains(ch))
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
