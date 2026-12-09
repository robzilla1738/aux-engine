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
    /// `\k<name>` — the participating capture among every group that shares
    /// the name. Duplicate names are legal in disjoint alternatives
    /// (ECMA-262 §22.2.1.1 Note 2), so the reference is a candidate list
    /// interned into [`Parsed::named_refs`].
    NamedBackRef(u16),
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
    /// Capture indices behind each `\k<name>` slot referenced by
    /// [`Kind::NamedBackRef`], in ascending capture order.
    pub(crate) named_refs: Vec<Vec<u16>>,
}

/// Whether `node` can match the empty string.
///
/// Conservative by construction: an unset backreference matches empty
/// (ECMA-262 §22.2.2.7.2), so backreferences are nullable whatever they point
/// at. Used to decide which matcher can enforce the
/// [`RepeatMatcher`](https://tc39.es/ecma262/#sec-runtime-semantics-repeatmatcher-abstract-operation)
/// empty-iteration rule.
pub(crate) fn nullable(node: &Node) -> bool {
    match &node.kind {
        Kind::Empty
        | Kind::Anchor(_)
        | Kind::Look { .. }
        | Kind::BackRef(_)
        | Kind::NamedBackRef(_) => true,
        Kind::Char(_) | Kind::Dot | Kind::Class(_) => false,
        Kind::Concat(parts) => parts.iter().all(nullable),
        Kind::Alt(parts) => parts.is_empty() || parts.iter().any(nullable),
        Kind::Capture { body, .. } => nullable(body),
        Kind::Modifier { body, .. } => nullable(body),
        Kind::Repeat { min, body, max, .. } => *min == 0 || nullable(body) || max == &Some(0),
    }
}

/// Inclusive range of the capture indices opened inside `node`, if any.
///
/// Capture indices are assigned in capture-opening order, so every capture
/// syntactically inside a subtree forms a contiguous range — exactly the
/// `parenIndex + 1 … parenIndex + parenCount` interval whose values
/// RepeatMatcher clears before each iteration.
pub(crate) fn capture_range(node: &Node) -> Option<(u16, u16)> {
    fn walk(node: &Node, range: &mut Option<(u16, u16)>) {
        match &node.kind {
            Kind::Capture { index, body, .. } => {
                *range = Some(match *range {
                    Some((low, high)) => (low.min(*index), high.max(*index)),
                    None => (*index, *index),
                });
                walk(body, range);
            }
            Kind::Concat(parts) | Kind::Alt(parts) => {
                for part in parts {
                    walk(part, range);
                }
            }
            Kind::Repeat { body, .. } | Kind::Modifier { body, .. } | Kind::Look { body, .. } => {
                walk(body, range);
            }
            Kind::Empty
            | Kind::Char(_)
            | Kind::Dot
            | Kind::Class(_)
            | Kind::Anchor(_)
            | Kind::BackRef(_)
            | Kind::NamedBackRef(_) => {}
        }
    }
    let mut range = None;
    walk(node, &mut range);
    range
}
