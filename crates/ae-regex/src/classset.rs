//! CharSet algebra for ECMA-262 `v`-mode (`unicodeSets`) class set expressions.
//!
//! Spec: ECMA-262 §22.2.2 (`CompileToCharSet`, `CharacterRange`,
//! `CharacterComplement`, `MaybeSimpleCaseFolding`, `AllCharacters`). A CharSet
//! is a set of CharSetElements; with `UnicodeSetsMode` an element is a sequence
//! of zero or more code points, and “an individual character is treated
//! interchangeably with a sequence of one character” — so one-code-point
//! sequences are stored as character ranges here, and `strings` only ever
//! holds the empty sequence or sequences of two or more code points.
//!
//! Complement uses the full code-point universe `U+0000..=U+10FFFF` in every
//! `v`-mode configuration rather than the fixed-point sub-universe that
//! `AllCharacters` specifies when both `v` and `i` are set. This is observably
//! equivalent: every compiled class element is a simple-case-folding fixed
//! point (operands are folded by `MaybeSimpleCaseFolding` at construction, and
//! scf is idempotent), and `CharacterSetMatcher` canonicalizes each input
//! character before testing membership, so no non-fixed code point can ever be
//! observed as a member or non-member of the complement. Using one universe
//! also keeps nested complementation (`[^\W]`, `[^[^a]]`) exactly involutive.

use crate::Flags;
use crate::text::simple_fold;

/// Inclusive range of every Unicode code point.
pub(crate) const UNIVERSE: (u32, u32) = (0, 0x10_FFFF);

/// A compiled class-set expression value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ClassSet {
    /// Sorted, disjoint, merged inclusive code-point ranges.
    pub(crate) ranges: Vec<(u32, u32)>,
    /// The empty sequence and sequences of two or more code points.
    /// Lexicographically sorted and deduplicated. Sequences of exactly one
    /// code point are never stored here; they are characters in `ranges`.
    pub(crate) strings: Vec<Vec<u32>>,
}

/// Merges sorted disjoint inclusive ranges, combining overlapping and
/// adjacent pairs.
fn normalize_ranges(ranges: &mut Vec<(u32, u32)>) {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges.iter() {
        if let Some(last) = out.last_mut()
            && start <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(end);
            continue;
        }
        out.push((start, end));
    }
    *ranges = out;
}

/// Merges `src` into `dst`; both must be sorted normalized range lists.
pub(crate) fn union_ranges(dst: &mut Vec<(u32, u32)>, src: &[(u32, u32)]) {
    dst.extend_from_slice(src);
    normalize_ranges(dst);
}

/// The complement of a sorted normalized range list within the whole
/// code-point universe.
pub(crate) fn complement_ranges(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    subtract_ranges(&[UNIVERSE], ranges)
}

/// `left - right` over sorted normalized range lists.
pub(crate) fn subtract_ranges(left: &[(u32, u32)], right: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(left.len());
    let mut rpos = 0;
    for &(start, end) in left {
        let mut cursor = start;
        while rpos < right.len() && right[rpos].1 < cursor {
            rpos += 1;
        }
        let mut scan = rpos;
        loop {
            if cursor > end {
                break;
            }
            let Some(&(rstart, rend)) = right.get(scan) else {
                out.push((cursor, end));
                break;
            };
            if rstart > end {
                out.push((cursor, end));
                break;
            }
            if rstart > cursor {
                out.push((cursor, rstart - 1));
            }
            if rend >= end {
                break;
            }
            cursor = rend.saturating_add(1);
            scan += 1;
        }
    }
    out
}

/// `left ∩ right` over sorted normalized range lists.
fn intersect_ranges(left: &[(u32, u32)], right: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut a = 0;
    let mut b = 0;
    while a < left.len() && b < right.len() {
        let start = left[a].0.max(right[b].0);
        let end = left[a].1.min(right[b].1);
        if start <= end {
            out.push((start, end));
        }
        if left[a].1 < right[b].1 {
            a += 1;
        } else {
            b += 1;
        }
    }
    out
}

impl ClassSet {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// One character, folded through `MaybeSimpleCaseFolding` when `v` and `i`
    /// are both set. Spec: ECMA-262 §22.2.2 (`ClassSetOperand :: ClassSetCharacter`).
    pub(crate) fn singleton(cp: u32, flags: Flags) -> Self {
        let cp = if flags.unicode_sets && flags.ignore_case {
            simple_fold(cp)
        } else {
            cp
        };
        let mut set = Self::new();
        set.add_char(cp);
        set
    }

    /// `CharacterRange` of two endpoints followed by `MaybeSimpleCaseFolding`.
    ///
    /// Spec: ECMA-262 §22.2.2 (`ClassSetRange`). The raw interval is built
    /// first — the endpoints themselves are not folded before the interval is
    /// formed — and then every element of the interval is mapped through scf.
    pub(crate) fn range(first: u32, last: u32, flags: Flags) -> Self {
        let mut set = Self::new();
        set.add_range(first, last);
        set.maybe_fold(flags);
        set
    }

    /// One string literal alternative, folded character-by-character when `v`
    /// and `i` are both set. Spec: ECMA-262 §22.2.2 (`ClassSetOperand ::
    /// ClassStringDisjunction` applying `MaybeSimpleCaseFolding`).
    pub(crate) fn string(sequence: &[u32], flags: Flags) -> Self {
        let mut set = Self::new();
        let folded: Vec<u32> = if flags.unicode_sets && flags.ignore_case {
            sequence.iter().map(|&cp| simple_fold(cp)).collect()
        } else {
            sequence.to_vec()
        };
        set.add_sequence(&folded);
        set
    }

    /// A resolved Unicode property, folded when required.
    ///
    /// Spec: ECMA-262 §22.2.2 (`UnicodePropertyValueExpression` applying
    /// `MaybeSimpleCaseFolding`).
    pub(crate) fn property(prop: &crate::props::PropertySet, flags: Flags) -> Self {
        let mut set = Self {
            ranges: prop.ranges.clone(),
            strings: prop.strings.clone(),
        };
        normalize_ranges(&mut set.ranges);
        set.normalize_strings();
        set.maybe_fold(flags);
        set
    }

    /// A negated resolved Unicode property — the complement is taken before
    /// case folding, never after. ECMA-262 §22.2.2.7.2: `\\P` negates the
    /// raw property CharSet and the result is then passed through
    /// MaybeSimpleCaseFolding, so `\\P{Lu}` with `i` still contains lowercase
    /// letters (they were never uppercase to begin with).
    pub(crate) fn property_negated(prop: &crate::props::PropertySet, flags: Flags) -> Self {
        let mut set = Self {
            ranges: complement_ranges(&{
                let mut raw = prop.ranges.clone();
                normalize_ranges(&mut raw);
                raw
            }),
            strings: Vec::new(),
        };
        normalize_ranges(&mut set.ranges);
        set.maybe_fold(flags);
        set
    }

    pub(crate) fn add_char(&mut self, cp: u32) {
        self.ranges.push((cp, cp));
        normalize_ranges(&mut self.ranges);
    }

    pub(crate) fn add_range(&mut self, first: u32, last: u32) {
        self.ranges.push((first, last));
        normalize_ranges(&mut self.ranges);
    }

    /// Adds one CharSetElement. Sequences of exactly one code point are
    /// characters; the empty sequence and longer sequences are strings.
    pub(crate) fn add_sequence(&mut self, sequence: &[u32]) {
        if sequence.len() == 1 {
            self.add_char(sequence[0]);
            return;
        }
        self.strings.push(sequence.to_vec());
        self.normalize_strings();
    }

    fn normalize_strings(&mut self) {
        self.strings.sort();
        self.strings.dedup();
    }

    /// The union of two CharSets.
    pub(crate) fn union(&self, other: &ClassSet) -> ClassSet {
        let mut out = self.clone();
        union_ranges(&mut out.ranges, &other.ranges);
        out.strings.extend(other.strings.iter().cloned());
        out.normalize_strings();
        out
    }

    /// The intersection of two CharSets. String elements intersect only with
    /// identical string elements; characters live in `ranges`, so the
    /// character/string partition is preserved exactly.
    pub(crate) fn intersection(&self, other: &ClassSet) -> ClassSet {
        let ranges = intersect_ranges(&self.ranges, &other.ranges);
        let strings = self
            .strings
            .iter()
            .filter(|s| other.strings.binary_search(*s).is_ok())
            .cloned()
            .collect();
        ClassSet { ranges, strings }
    }

    /// The CharSet containing the elements of `self` which are not also
    /// elements of `other`. Spec: ECMA-262 §22.2.2 (`ClassSubtraction`).
    pub(crate) fn subtraction(&self, other: &ClassSet) -> ClassSet {
        let ranges = subtract_ranges(&self.ranges, &other.ranges);
        let strings = self
            .strings
            .iter()
            .filter(|s| other.strings.binary_search(*s).is_err())
            .cloned()
            .collect();
        ClassSet { ranges, strings }
    }

    /// `CharacterComplement` — the universe minus this set. Only defined for
    /// string-free sets; the early errors of ECMA-262 §22.2.1.1 guarantee that
    /// no complement ever sees a string element.
    pub(crate) fn complement(&self) -> ClassSet {
        debug_assert!(
            self.strings.is_empty(),
            "complement of a string-containing class is an early error"
        );
        ClassSet {
            ranges: complement_ranges(&self.ranges),
            strings: Vec::new(),
        }
    }

    /// Maps every element character-by-character through simple case folding
    /// when both `v` and `i` are set (`MaybeSimpleCaseFolding`).
    ///
    /// Rather than iterating every code point of wide ranges, the fold image
    /// is computed as `(R − N) ∪ scf(R ∩ N)` where `N` is the sparse set of
    /// code points whose simple folding differs from themselves. Fixed points
    /// map to themselves, so this is exactly the direct image.
    fn maybe_fold(&mut self, flags: Flags) {
        // ECMA-262 §22.2.2.7.2: MaybeSimpleCaseFolding applies under either
        // unicode mode (u or v, per HasEitherUnicodeFlag) — property
        // escapes cannot even parse without one — not under v alone.
        if !(flags.unicode_mode() && flags.ignore_case) {
            return;
        }
        let nonfixed = nonfixed_fold_points();
        let mut ranges = subtract_ranges(&self.ranges, nonfixed);
        let mut moved: Vec<(u32, u32)> = Vec::new();
        for cp in intersect_ranges(&self.ranges, nonfixed) {
            for value in cp.0..=cp.1 {
                let folded = simple_fold(value);
                moved.push((folded, folded));
            }
        }
        union_ranges(&mut ranges, &moved);
        self.ranges = ranges;
        for string in &mut self.strings {
            for cp in string.iter_mut() {
                *cp = simple_fold(*cp);
            }
        }
        self.normalize_strings();
    }
}

/// The domain of non-identity simple case folding: code points `c` with
/// `scf(c) ≠ c`. Computed once per process; in Unicode 18 this is a few
/// thousand scattered code points.
fn nonfixed_fold_points() -> &'static [(u32, u32)] {
    static POINTS: std::sync::OnceLock<Vec<(u32, u32)>> = std::sync::OnceLock::new();
    POINTS.get_or_init(|| {
        let mut ranges = Vec::new();
        let mut cp = 0u32;
        loop {
            if simple_fold(cp) != cp {
                ranges.push((cp, cp));
            }
            if cp == 0x10_FFFF {
                break;
            }
            cp += 1;
        }
        normalize_ranges(&mut ranges);
        ranges
    })
}
