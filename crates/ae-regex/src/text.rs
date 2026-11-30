//! UTF-16 predicates shared by the NFA and the backtracker.
//!
//! Spec: ECMA-262 §22.2.2.4 (line terminators), §22.2.2.6 (character classes),
//! §22.2.2.8 (word characters). With the `u` flag, `.` and a literal astral
//! character consume a Unicode code point; otherwise they consume one code unit.
//! `\w` / `\W` with `u` use XID_Continue (a practical Unicode identifier
//! continuation set) rather than the full `UnicodeID_Continue` plus extra
//! connector punctuation beyond `_`.

use crate::Flags;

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

pub(crate) fn fold_eq(left: u32, right: u32, ignore_case: bool) -> bool {
    if left == right {
        return true;
    }
    ignore_case && fold_cp(left) == fold_cp(right)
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

pub(crate) fn is_word(cp: u32, unicode: bool) -> bool {
    if !unicode {
        return matches!(cp, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F);
    }
    cp == u32::from('_')
        || char::from_u32(cp).is_some_and(unicode_ident::is_xid_continue)
        || is_digit(cp)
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

pub(crate) fn eat_dot(input: &[u16], ip: usize, flags: Flags) -> Option<usize> {
    let (cp, n) = read_atom(input, ip, flags.unicode)?;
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

pub(crate) fn class_matches(class: &crate::ast::Class, cp: u32, flags: Flags) -> bool {
    let mut hit = false;
    if class.digits && is_digit(cp) {
        hit = true;
    }
    if class.word && is_word(cp, flags.unicode) {
        hit = true;
    }
    if class.space && is_space(cp) {
        hit = true;
    }
    let folded = if flags.ignore_case { fold_cp(cp) } else { cp };
    for &(start, end) in &class.ranges {
        if start == CLASS_MARKER {
            let yes = match end {
                1 => !is_digit(cp),
                2 => !is_word(cp, flags.unicode),
                3 => !is_space(cp),
                _ => false,
            };
            if yes {
                hit = true;
            }
            continue;
        }
        if (start..=end).contains(&cp) || (flags.ignore_case && (start..=end).contains(&folded)) {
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
                // §22.2.2.3: without `m`, `$` matches the end or the position
                // before one trailing LineTerminator, not before two.
                ip == input.len()
                    || (ip.saturating_add(1) == input.len()
                        && input
                            .get(ip)
                            .copied()
                            .is_some_and(|unit| is_line_terminator(u32::from(unit))))
            }
        }
        crate::ast::Anchor::WordBoundary => word_boundary(input, ip, flags),
        crate::ast::Anchor::NonWordBoundary => !word_boundary(input, ip, flags),
    }
}

fn word_boundary(input: &[u16], ip: usize, flags: Flags) -> bool {
    let left =
        prev_atom(input, ip, flags.unicode).is_some_and(|(cp, _)| is_word(cp, flags.unicode));
    let right =
        read_atom(input, ip, flags.unicode).is_some_and(|(cp, _)| is_word(cp, flags.unicode));
    left != right
}

pub(crate) fn is_ascii_digit_cp(cp: u32) -> bool {
    (u32::from(b'0')..=u32::from(b'9')).contains(&cp)
}
