//! Pattern AST for ECMA-262 §22.2.2.

/// One pattern node. Children are owned so the tree can outlive the parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Stable identity used by failure memoization.
    pub id: u32,
    /// Node kind.
    pub kind: Kind,
}

/// Pattern constructs the engines know how to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Empty match.
    Empty,
    /// One Unicode scalar (BMP or astral). Engines expand non-unicode astral
    /// literals into surrogate pairs at compile time.
    Char(u32),
    /// `.`
    Dot,
    /// Character class.
    Class(Class),
    /// Concatenation, left to right.
    Concat(Vec<Node>),
    /// `|` alternatives, left alternative first (ECMA-262 leftmost-first).
    Alt(Vec<Node>),
    /// Quantifier.
    Repeat {
        /// Repeated pattern.
        body: Box<Node>,
        /// Minimum repetitions. Exact up to `u128::MAX`.
        min: u128,
        /// Maximum repetitions. `None` is unbounded.
        max: Option<u128>,
        /// `true` when the quantifier is lazy (`?`).
        lazy: bool,
        /// The written minimum overflowed `u128`. A consuming body cannot
        /// satisfy it; a nullable body is taken without looping the counter.
        min_saturates: bool,
    },
    /// Capturing group.
    Capture {
        /// 1-based group index.
        index: u16,
        /// ECMA-262 §22.2.1 `GroupName`, decoded to its canonical string.
        /// `None` is an unnamed capture.
        name: Option<String>,
        /// Group body.
        body: Box<Node>,
    },
    /// `^`, `$`, `\b`, `\B`.
    Anchor(Anchor),
    /// `\1` … backreference. 1-based.
    BackRef(u16),
    /// Lookahead / lookbehind.
    Look {
        /// `true` for lookahead, `false` for lookbehind.
        ahead: bool,
        /// `true` for positive.
        positive: bool,
        /// Assertion body.
        body: Box<Node>,
    },
    /// `(?flags:...)` / `(?flags-flags:...)` regexp modifiers — the body is
    /// compiled with the flag adjustments applied over the enclosing flags.
    /// Bits: 1 = ignoreCase, 2 = multiline, 4 = dotAll (the only flags the
    /// regexp-modifiers proposal allows inline).
    Modifier {
        /// Flags switched on inside the group.
        set: u8,
        /// Flags switched off inside the group.
        clear: u8,
        /// Group body.
        body: Box<Node>,
    },
}

/// A character class, possibly negated, possibly containing shorthands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    /// `[^...]`.
    pub negated: bool,
    /// Inclusive code-point ranges.
    pub ranges: Vec<(u32, u32)>,
    /// `\d` contributed.
    pub digits: bool,
    /// `\w` contributed.
    pub word: bool,
    /// `\s` contributed.
    pub space: bool,
}

impl Class {
    pub(crate) fn empty(negated: bool) -> Self {
        Self {
            negated,
            ranges: Vec::new(),
            digits: false,
            word: false,
            space: false,
        }
    }
}

/// Zero-width assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// `^`
    Start,
    /// `$`
    End,
    /// `\b`
    WordBoundary,
    /// `\B`
    NonWordBoundary,
}

/// Metadata for one named capturing group.
///
/// Spec: ECMA-262 §22.2.1 (`GroupSpecifier` / `GroupName`) and §22.2.1.10
/// (`CapturingGroupName`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedCapture {
    /// 1-based capture index used by numeric backreferences and result arrays.
    pub index: u16,
    /// Canonical decoded group name. Unicode escape sequences in the pattern are
    /// decoded before comparison, as specified by `CapturingGroupName`.
    pub name: String,
}

/// A parsed pattern plus the facts the engine selector needs.
#[derive(Debug, Clone)]
pub(crate) struct Parsed {
    pub(crate) node: Node,
    pub(crate) groups: u16,
    pub(crate) has_backref: bool,
    pub(crate) named_groups: Vec<NamedCapture>,
}
