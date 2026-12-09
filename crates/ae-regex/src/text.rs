//! UTF-16 predicates shared by the NFA and the backtracker.
//!
//! Spec: ECMA-262 §22.2.2.4 (assertions), §22.2.2.7.1 (`CharacterSetMatcher`),
//! and §22.2.2.9.3 (`WordCharacters`). With the `u` flag, `.` and a literal astral
//! character consume a Unicode code point; otherwise they consume one code unit.
//! `\w` / `\W` are the ECMA-262 ASCII word set; with both `u` and `i`
//! they also include non-ASCII characters whose canonical form is in that set.

use icu_casemap::CaseMapperBorrowed;
use icu_locale_core::LanguageIdentifier;

use std::sync::OnceLock;

use crate::Flags;

/// The Unicode simple case-folding mapping of one code point.
///
/// Spec: ECMA-262 §22.2.2 (`Canonicalize` in Unicode mode and the scf references
/// of `MaybeSimpleCaseFolding`, both §22.2.2). Code points that are not Unicode
/// scalar values (lone surrogates) fold to themselves.
pub(crate) fn simple_fold(cp: u32) -> u32 {
    char::from_u32(cp).map_or(cp, |ch| {
        u32::from(CaseMapperBorrowed::new().simple_fold(ch))
    })
}

/// Canonical comparison character for ECMA-262 case-insensitive matching.
///
/// Spec: ECMA-262 §22.2.2.7.3 (`Canonicalize`). Unicode patterns (`u` or `v`,
/// per `HasEitherUnicodeFlag`) use the Unicode simple case-folding mapping
/// from ICU4X. BMP patterns use the root Unicode Default Case Conversion to
/// uppercase, keep the original character when that mapping is not exactly
/// one UTF-16 code unit, and never map a non-ASCII character into ASCII.
pub(crate) fn canonicalize(cp: u32, flags: Flags) -> u32 {
    if !flags.ignore_case {
        return cp;
    }
    if flags.unicode_mode() {
        return simple_fold(cp);
    }
    if cp > 0xFFFF {
        return cp;
    }
    if cp < 128 {
        return char::from_u32(cp).map_or(cp, |ch| u32::from(ch.to_ascii_uppercase()));
    }
    let index = usize::try_from(cp).unwrap_or(0);
    let table =
        BMP_CANONICAL.get_or_init(|| (0..=0xFFFFu32).map(canonicalize_bmp_uncached).collect());
    table.get(index).copied().unwrap_or(cp)
}

static BMP_CANONICAL: OnceLock<Vec<u32>> = OnceLock::new();

fn canonicalize_bmp_uncached(cp: u32) -> u32 {
    let Some(ch) = char::from_u32(cp) else {
        return cp;
    };
    let mut utf8 = [0; 4];
    let mapped = CaseMapperBorrowed::new()
        .uppercase_to_string(ch.encode_utf8(&mut utf8), &LanguageIdentifier::UNKNOWN);
    if mapped.encode_utf16().count() != 1 {
        return cp;
    }
    let Some(mapped_ch) = mapped.chars().next() else {
        return cp;
    };
    let mapped_cp = u32::from(mapped_ch);
    if cp >= 128 && mapped_cp < 128 {
        return cp;
    }
    mapped_cp
}

pub(crate) fn fold_eq(left: u32, right: u32, flags: Flags) -> bool {
    if left == right {
        return true;
    }
    canonicalize(left, flags) == canonicalize(right, flags)
}

pub(crate) fn is_line_terminator(cp: u32) -> bool {
    matches!(cp, 0x0A | 0x0D | 0x2028 | 0x2029)
}

pub(crate) fn is_digit(cp: u32) -> bool {
    (0x30..=0x39).contains(&cp)
}

pub(crate) fn is_space(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x0A
            | 0x0B
            | 0x0C
            | 0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    ) || (0x2000..=0x200A).contains(&cp)
}

pub(crate) fn is_ascii_word(cp: u32) -> bool {
    matches!(cp, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F)
}

/// Membership in `WordCharacters` for one input character.
///
/// Spec: ECMA-262 §22.2.2.9.3. The extra Unicode characters exist only when
/// both Unicode-mode matching and `i` are active.
pub(crate) fn is_word_char(cp: u32, flags: Flags) -> bool {
    if is_ascii_word(cp) {
        return true;
    }
    flags.unicode_mode() && flags.ignore_case && is_ascii_word(canonicalize(cp, flags))
}

pub(crate) fn read_unit(input: &[u16], ip: usize) -> Option<u32> {
    input.get(ip).copied().map(u32::from)
}

/// Reads one code point when `unicode` is set, otherwise one code unit.
pub(crate) fn read_atom(input: &[u16], ip: usize, unicode: bool) -> Option<(u32, usize)> {
    let unit = read_unit(input, ip)?;
    if !unicode {
        return Some((unit, 1));
    }
    if (0xD800..=0xDBFF).contains(&unit) {
        if let Some(low) = input.get(ip + 1).copied()
            && (0xDC00..=0xDFFF).contains(&low)
        {
            let cp = 0x10000 + (u32::from(unit - 0xD800) << 10) + u32::from(low - 0xDC00);
            return Some((cp, 2));
        }
    }
    Some((unit, 1))
}

/// `AdvanceStringIndex` (ECMA-262 §22.2.7.3): the next index a search attempt
/// may start from after the attempt at `index` failed.
///
/// In Unicode mode an index that opens a surrogate pair moves past the whole
/// code point, so a pattern can never match half of an astral character — the
/// spec's `matcher` sees a `List` of code points there. Every other index moves
/// exactly one code unit.
pub(crate) fn advance_index(input: &[u16], index: usize, unicode: bool) -> usize {
    let next = index.saturating_add(1);
    if !unicode {
        return next;
    }
    match (input.get(index), input.get(next)) {
        (Some(&high), Some(&low))
            if (0xD800..=0xDBFF).contains(&high) && (0xDC00..=0xDFFF).contains(&low) =>
        {
            next + 1
        }
        _ => next,
    }
}

pub(crate) fn eat_dot(input: &[u16], ip: usize, flags: Flags) -> Option<usize> {
    let (cp, n) = read_atom(input, ip, flags.unicode_mode())?;
    if !flags.dot_all && is_line_terminator(cp) {
        return None;
    }
    Some(n)
}

/// Code point that cannot appear in a pattern. A class range starting here is a
/// complement shorthand marker (`1` = non-digit, `2` = non-word, `3` = non-space),
/// written by the parser for `[\D]` / `[\W]` / `[\S]`.
pub(crate) const CLASS_MARKER: u32 = 0x11_0000;

pub(crate) fn prev_atom(input: &[u16], ip: usize, unicode: bool) -> Option<(u32, usize)> {
    if ip == 0 || ip > input.len() {
        return None;
    }
    if unicode && ip >= 2 {
        let low = u32::from(*input.get(ip - 1)?);
        let high = u32::from(*input.get(ip - 2)?);
        if (0xD800..=0xDBFF).contains(&high) && (0xDC00..=0xDFFF).contains(&low) {
            let cp = 0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00);
            return Some((cp, 2));
        }
    }
    Some((u32::from(*input.get(ip - 1)?), 1))
}

/// Tests a class against one input character.
///
/// Spec: ECMA-262 §22.2.2.7.1 (`CharacterSetMatcher`) canonicalizes the input
/// character before comparing it with the class. The parser stores finite
/// ranges as their canonical image when `i` is active, so range membership can
/// compare that canonical character directly.
pub(crate) fn class_matches(class: &crate::ast::Class, cp: u32, flags: Flags) -> bool {
    let canonical = canonicalize(cp, flags);
    let mut hit = false;
    if class.digits && is_digit(canonical) {
        hit = true;
    }
    if class.word && is_ascii_word(canonical) {
        hit = true;
    }
    if class.space && is_space(canonical) {
        hit = true;
    }
    for &(start, end) in &class.ranges {
        if start == CLASS_MARKER {
            let yes = match end {
                1 => !is_digit(canonical),
                2 => !is_ascii_word(canonical),
                3 => !is_space(canonical),
                _ => false,
            };
            if yes {
                hit = true;
            }
            continue;
        }
        if (start..=end).contains(&canonical) {
            hit = true;
        }
    }
    if class.negated { !hit } else { hit }
}

pub(crate) fn anchor_matches(
    kind: crate::ast::Anchor,
    input: &[u16],
    ip: usize,
    flags: Flags,
) -> bool {
    match kind {
        crate::ast::Anchor::Start => {
            ip == 0
                || (flags.multiline
                    && input
                        .get(ip.wrapping_sub(1))
                        .copied()
                        .is_some_and(|unit| is_line_terminator(u32::from(unit))))
        }
        crate::ast::Anchor::End => {
            if flags.multiline {
                ip == input.len()
                    || input
                        .get(ip)
                        .copied()
                        .is_some_and(|unit| is_line_terminator(u32::from(unit)))
            } else {
                // ECMA-262 §22.2.2.3: without `m`, `$` matches only the very
                // end of the input — there is no before-final-newline
                // relaxation in ECMAScript (unlike Python or Ruby).
                ip == input.len()
            }
        }
        crate::ast::Anchor::WordBoundary => word_boundary(input, ip, flags),
        crate::ast::Anchor::NonWordBoundary => !word_boundary(input, ip, flags),
    }
}

fn word_boundary(input: &[u16], ip: usize, flags: Flags) -> bool {
    let left =
        prev_atom(input, ip, flags.unicode_mode()).is_some_and(|(cp, _)| is_word_char(cp, flags));
    let right =
        read_atom(input, ip, flags.unicode_mode()).is_some_and(|(cp, _)| is_word_char(cp, flags));
    left != right
}

pub(crate) fn is_ascii_digit_cp(cp: u32) -> bool {
    (u32::from(b'0')..=u32::from(b'9')).contains(&cp)
}
