//! Compiled character-class predicates.
//!
//! The parser stores a class as the finite canonical image ranges plus the
//! shorthand flags (`\d`, `\w`, `\s`) and complement markers. This module
//! compiles that representation once per pattern into a sorted, merged
//! membership table with an ASCII fast path, so matching one input character
//! costs one bitmap probe or a binary search instead of a linear scan over
//! every property range.
//!
//! Spec: ECMA-262 §22.2.2.7.1 (`CharacterSetMatcher`), §22.2.2.9
//! (`CharacterClassEscape` / `CompileToCharSet`), and §22.2.2.7.3
//! (`Canonicalize`).

use crate::Flags;
use crate::ast::Class;
use crate::text::{self, canonicalize};

const CLASS_MARKER: u32 = text::CLASS_MARKER;

/// A character class with its ranges normalized for fast membership tests.
#[derive(Debug, Clone)]
pub(crate) struct ClassMatcher {
    /// Sorted, disjoint, merged inclusive ranges, excluding complement markers.
    ranges: Box<[(u32, u32)]>,
    /// Membership bits for code points `0..128` before negation/complement
    /// shorthands. Two words cover the whole ASCII range.
    ascii: [u64; 2],
    digits: bool,
    word: bool,
    space: bool,
    /// `\D`, `\W`, `\S` markers contribute their own positive test before the
    /// class negation is applied (matching the parser's marker encoding).
    non_digits: bool,
    non_word: bool,
    non_space: bool,
    negated: bool,
}

impl ClassMatcher {
    /// Compiles a parsed class into its normalized membership form.
    pub(crate) fn compile(class: &Class) -> Self {
        let mut finite: Vec<(u32, u32)> = Vec::with_capacity(class.ranges.len());
        let mut non_digits = false;
        let mut non_word = false;
        let mut non_space = false;
        for &(start, end) in &class.ranges {
            if start == CLASS_MARKER {
                match end {
                    1 => non_digits = true,
                    2 => non_word = true,
                    3 => non_space = true,
                    _ => {}
                }
                continue;
            }
            if start <= end {
                finite.push((start, end));
            }
        }
        finite.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(finite.len());
        for (start, end) in finite {
            if let Some(last) = merged.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            merged.push((start, end));
        }
        let mut ascii = [0u64; 2];
        for &(start, end) in &merged {
            if start >= 128 {
                break;
            }
            let last = end.min(127);
            let mut cp = start;
            loop {
                let word = usize::try_from(cp / 64).unwrap_or(1);
                if let Some(cell) = ascii.get_mut(word) {
                    *cell |= 1u64 << (cp % 64);
                }
                if cp == last {
                    break;
                }
                cp = cp.saturating_add(1);
            }
        }
        Self {
            ranges: merged.into_boxed_slice(),
            ascii,
            digits: class.digits,
            word: class.word,
            space: class.space,
            non_digits,
            non_word,
            non_space,
            negated: class.negated,
        }
    }

    /// Tests one input character against this class.
    #[inline]
    pub(crate) fn matches(&self, cp: u32, flags: Flags) -> bool {
        let canonical = if flags.ignore_case {
            canonicalize(cp, flags)
        } else {
            cp
        };
        self.matches_canonical(canonical)
    }

    #[inline]
    fn matches_canonical(&self, cp: u32) -> bool {
        let mut hit = (self.digits && text::is_digit(cp))
            || (self.word && text::is_ascii_word(cp))
            || (self.space && text::is_space(cp))
            || (self.non_digits && !text::is_digit(cp))
            || (self.non_word && !text::is_ascii_word(cp))
            || (self.non_space && !text::is_space(cp));
        if cp < 128 {
            let word = usize::try_from(cp / 64).unwrap_or(0);
            if let Some(cell) = self.ascii.get(word) {
                if cell & (1u64 << (cp % 64)) != 0 {
                    hit = true;
                }
            }
        } else {
            let index = self.ranges.partition_point(|&(_, end)| end < cp);
            if let Some(&(start, end)) = self.ranges.get(index) {
                if cp >= start && cp <= end {
                    hit = true;
                }
            }
        }
        if self.negated { !hit } else { hit }
    }
}
