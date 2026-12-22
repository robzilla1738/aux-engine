#![forbid(unsafe_code)]
#![allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::fn_params_excessive_bools,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_arguments,
    clippy::single_match_else,
    clippy::bool_to_int_with_if,
    clippy::unnecessary_wraps,
    clippy::unused_self,
    clippy::manual_is_variant_and,
    clippy::redundant_closure,
    clippy::collapsible_if,
    clippy::useless_conversion,
    clippy::map_unwrap_or,
    clippy::match_same_arms,
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::option_if_let_else,
    clippy::range_plus_one,
    clippy::redundant_closure_for_method_calls,
    clippy::cloned_instead_of_copied,
    clippy::implicit_clone,
    clippy::if_not_else,
    clippy::redundant_else,
    clippy::unreadable_literal,
    clippy::match_wildcard_for_single_variants,
    clippy::needless_range_loop,
    clippy::manual_let_else,
    clippy::semicolon_if_nothing_returned
)]

//! ECMA-262 regular expressions.
//!
//! Spec: ECMA-262 (16th edition, 2025) §22.2 (`RegExp`), §22.2.1 (pattern grammar),
//! §22.2.2 (pattern semantics), and Annex B.1.4 (legacy octal escapes in non-unicode patterns).
//!
//! Patterns without backreferences run on a prioritized NFA whose failure states are
//! memoized by `(state, input index)`, so nested quantifiers such as `(?:a+)+` are
//! linear in the input. Patterns with backreferences use an explicit-stack backtracker.
//! Neither engine recurses on the Rust call stack per input character.

mod ast;
mod backtrack;
mod class;
mod classset;
mod emoji_sequences;
mod nfa;
mod parse;
mod props;
mod text;
mod unicode17;

use std::fmt;

use ae_base::stack;

pub use ast::{NamedCapture, Node};
use backtrack::BacktrackProgram;
use nfa::Nfa;

/// Which matcher a compiled pattern selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// Prioritized NFA with failure memoization. Linear in the input for a fixed pattern
    /// that has no backreferences.
    Linear,
    /// Explicit-stack backtracker. Selected when the pattern contains a backreference
    /// (ECMA-262 §22.2.2.10), which is not a regular language.
    Backtrack,
}

/// A compiled ECMAScript pattern.
#[derive(Debug, Clone)]
pub struct RegExp {
    source: String,
    flags: Flags,
    engine: Engine,
    groups: u16,
    named_groups: Vec<NamedCapture>,
}

#[derive(Debug, Clone)]
enum Engine {
    Linear(Nfa),
    Backtrack(BacktrackProgram),
}

/// Syntax or execution error for a pattern. Execution never panics on hostile input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexError {
    /// Human-readable diagnostic.
    pub message: String,
    /// Byte offset into the pattern, when the failure is syntactic.
    pub offset: Option<usize>,
}

impl RegexError {
    /// Whether the pattern nests deeper than the native stack allows, which
    /// script observes as a `RangeError`, rather than breaking the grammar.
    #[must_use]
    pub fn is_stack_exhausted(&self) -> bool {
        self.message == stack::EXHAUSTED_MESSAGE
    }
}

/// Refuses to go one nesting level deeper once the native stack is used up.
pub(crate) fn check_stack() -> Result<(), RegexError> {
    if stack::exhausted() {
        return Err(RegexError {
            message: stack::EXHAUSTED_MESSAGE.to_owned(),
            offset: None,
        });
    }
    Ok(())
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.offset {
            Some(offset) => write!(f, "regex error at {offset}: {}", self.message),
            None => write!(f, "regex error: {}", self.message),
        }
    }
}

impl std::error::Error for RegexError {}

/// Flag set from ECMA-262 §22.2.3.1, plus the `d` (`hasIndices`) flag which does not
/// change the match span this engine reports.
/// Extracts the inline-modifiable `i`/`m`/`s` bits of a pattern's flags
/// (regexp-modifiers proposal — only those three may be scoped inline).
pub(crate) fn initial_mods(flags: Flags) -> u8 {
    u8::from(flags.ignore_case) | u8::from(flags.multiline) << 1 | u8::from(flags.dot_all) << 2
}

/// Rebuilds a flag set with inline-scoped `i`/`m`/`s` bits applied; every
/// non-modifiable flag passes through unchanged.
pub(crate) fn flags_with_mods(flags: Flags, mods: u8) -> Flags {
    let mut out = flags;
    out.ignore_case = mods & 1 != 0;
    out.multiline = mods & 2 != 0;
    out.dot_all = mods & 4 != 0;
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    /// `g`
    pub global: bool,
    /// `i`
    pub ignore_case: bool,
    /// `m`
    pub multiline: bool,
    /// `s`
    pub dot_all: bool,
    /// `u`
    pub unicode: bool,
    /// `v` (`unicodeSets`). Mutually exclusive with `u` (ECMA-262 §22.2.3.2 step 7).
    pub unicode_sets: bool,
    /// `y`
    pub sticky: bool,
    /// `d` — accepted. Match indices are the capture spans already returned.
    pub has_indices: bool,
}

impl Flags {
    /// Parses a flags string.
    ///
    /// Spec: ECMA-262 §22.2.3.2 (`RegExp` construction) steps 4-7 — duplicate
    /// flags are a syntax error, and the flags string may not contain both
    /// `u` and `v`.
    ///
    /// # Errors
    /// Duplicate or unknown flags, or the mutually exclusive `u`/`v` pair.
    pub fn parse(text: &str) -> Result<Self, RegexError> {
        let mut flags = Self {
            global: false,
            ignore_case: false,
            multiline: false,
            dot_all: false,
            unicode: false,
            unicode_sets: false,
            sticky: false,
            has_indices: false,
        };
        for (offset, ch) in text.char_indices() {
            let bit = match ch {
                'g' => &mut flags.global,
                'i' => &mut flags.ignore_case,
                'm' => &mut flags.multiline,
                's' => &mut flags.dot_all,
                'u' => &mut flags.unicode,
                'v' => &mut flags.unicode_sets,
                'y' => &mut flags.sticky,
                'd' => &mut flags.has_indices,
                _ => {
                    return Err(RegexError {
                        message: format!("unknown flag '{ch}'"),
                        offset: Some(offset),
                    });
                }
            };
            if *bit {
                return Err(RegexError {
                    message: format!("duplicate flag '{ch}'"),
                    offset: Some(offset),
                });
            }
            *bit = true;
        }
        if flags.unicode && flags.unicode_sets {
            return Err(RegexError {
                message: "flags 'u' and 'v' are mutually exclusive".to_owned(),
                offset: None,
            });
        }
        Ok(flags)
    }

    /// `HasEitherUnicodeFlag` — true when `u` or `v` is set.
    ///
    /// Spec: ECMA-262 §22.2.2 (`HasEitherUnicodeFlag`). Everywhere the pattern
    /// grammar uses the `[UnicodeMode]` parameter, either flag enables it.
    pub(crate) fn unicode_mode(self) -> bool {
        self.unicode || self.unicode_sets
    }
}

/// One successful match. Indices are UTF-16 code units into the searched text.
/// Group 0 is the full match. Missing optional groups are `None`.
///
/// `group_spans` preserves the CaptureRange start and end positions described
/// by ECMA-262 §22.2.2.1. It is parallel to `groups`: both include group 0,
/// have the same length, and use `None` for a capture that did not participate.
/// Keeping the spans alongside the historical capture text is what allows an
/// embedder to implement the `/d` (`hasIndices`) result shape without
/// re-scanning capture text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Start code unit of the full match.
    pub start: usize,
    /// End code unit (exclusive) of the full match.
    pub end: usize,
    /// Capture text slots, including group 0.
    pub groups: Vec<Option<Vec<u16>>>,
    /// Capture start/end code-unit spans, including group 0. Each tuple is
    /// `(start, end)`, with `end` exclusive.
    pub group_spans: Vec<Option<(usize, usize)>>,
}

impl RegExp {
    /// Compiles `pattern` with `flags`.
    ///
    /// Spec: ECMA-262 §22.2.3.2 `RegExpCreate` / §22.2.1 pattern grammar.
    ///
    /// # Errors
    /// Returns [`RegexError`] for a syntax error. Does not panic.
    pub fn compile(pattern: &str, flags: &str) -> Result<Self, RegexError> {
        let flags = Flags::parse(flags)?;
        let parsed = parse::parse(pattern, flags)?;
        let groups = parsed.groups;
        let engine = if parsed.has_backref {
            Engine::Backtrack(BacktrackProgram::compile(
                &parsed.node,
                flags,
                groups,
                &parsed.named_refs,
            )?)
        } else if let Some(nfa) = Nfa::compile(&parsed.node, flags, groups) {
            Engine::Linear(nfa)
        } else {
            Engine::Backtrack(BacktrackProgram::compile(
                &parsed.node,
                flags,
                groups,
                &parsed.named_refs,
            )?)
        };
        Ok(Self {
            source: pattern.to_owned(),
            flags,
            engine,
            groups,
            named_groups: parsed.named_groups,
        })
    }

    /// Validates a pattern and flags without compiling either matcher.
    ///
    /// This is the parser-time entry point for JavaScript regular-expression
    /// literals: it performs the same flag and ECMA-262 §22.2.1 pattern syntax
    /// checks as [`RegExp::compile`], including capture-name early errors, but
    /// does not allocate automaton or backtracking bytecode.
    ///
    /// # Errors
    /// Returns the same syntax [`RegexError`] that compilation would return.
    pub fn validate(pattern: &str, flags: &str) -> Result<(), RegexError> {
        let flags = Flags::parse(flags)?;
        parse::parse(pattern, flags)?;
        Ok(())
    }

    /// Pattern source, without flags.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Parsed flags.
    #[must_use]
    pub fn flags(&self) -> Flags {
        self.flags
    }

    /// Matcher selected for this pattern.
    #[must_use]
    pub fn engine_kind(&self) -> EngineKind {
        match self.engine {
            Engine::Linear(_) => EngineKind::Linear,
            Engine::Backtrack(_) => EngineKind::Backtrack,
        }
    }

    /// Number of capturing groups, not counting the full match.
    #[must_use]
    pub fn group_count(&self) -> u16 {
        self.groups
    }

    /// Named captures in capture-opening order.
    ///
    /// Names are canonical Unicode strings: escape sequences used inside the
    /// pattern's `GroupName` have been decoded as required by ECMA-262
    /// §22.2.1.10 (`CapturingGroupName`). A name may appear more than once
    /// when its groups sit in disjoint alternatives — see
    /// ECMA-262 §22.2.1.1 Note 2 — and each occurrence keeps its own entry.
    #[must_use]
    pub fn named_groups(&self) -> &[NamedCapture] {
        &self.named_groups
    }

    /// Looks up a canonical capture name and returns its first 1-based group
    /// index.
    ///
    /// A name shared by duplicate groups has one entry per group; which one
    /// participates is only known after a match, so this returns the first.
    #[must_use]
    pub fn group_index(&self, name: &str) -> Option<u16> {
        self.named_groups
            .iter()
            .find(|capture| capture.name == name)
            .map(|capture| capture.index)
    }

    /// Searches `text` under ECMA-262 §22.2.7.2 (`RegExpBuiltinExec`) starting rules.
    ///
    /// `from` is the first code unit that may participate (the `lastIndex` for `g`/`y`).
    /// When `sticky` is set on the pattern, or `force_sticky` is true, the match must
    /// begin at `from`. `^` still means the start of the input (or a line, when `/m`),
    /// not the search cursor.
    ///
    /// # Errors
    /// Reserved for engine limits that are reported instead of panicking. Current
    /// patterns either match, fail, or return a syntax error at compile time.
    pub fn exec_units(
        &self,
        text: &[u16],
        from: usize,
        force_sticky: bool,
    ) -> Result<Option<Match>, RegexError> {
        let sticky = self.flags.sticky || force_sticky;
        let found = match &self.engine {
            Engine::Linear(nfa) => nfa.exec(text, from, sticky)?,
            Engine::Backtrack(program) => program.exec(text, from, sticky)?,
        };
        Ok(found)
    }

    /// [`RegExp::exec_units`] on a Unicode scalar string. The string is encoded as UTF-16.
    ///
    /// # Errors
    /// Same as [`RegExp::exec_units`].
    pub fn exec(&self, text: &str, from_code_unit: usize) -> Result<Option<Match>, RegexError> {
        let units = utf16(text);
        self.exec_units(&units, from_code_unit, false)
    }

    /// `RegExp.prototype.test` equivalent for a full string, from index 0, ignoring sticky.
    ///
    /// # Errors
    /// Same as [`RegExp::exec_units`].
    pub fn test(&self, text: &str) -> Result<bool, RegexError> {
        Ok(self.exec(text, 0)?.is_some())
    }
}

pub(crate) fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[cfg(test)]
mod tests {
    use super::{EngineKind, RegExp, RegexError};
    use std::time::Instant;

    fn matched(pattern: &str, flags: &str, text: &str) -> Result<Option<String>, RegexError> {
        let re = RegExp::compile(pattern, flags)?;
        let Some(found) = re.exec(text, 0)? else {
            return Ok(None);
        };
        let full = found
            .groups
            .first()
            .and_then(|group| group.as_ref())
            .map(|units| String::from_utf16_lossy(units));
        Ok(full)
    }

    fn require_exec(re: &RegExp, text: &str) -> Result<super::Match, RegexError> {
        re.exec(text, 0)?.ok_or_else(|| RegexError {
            message: format!("expected '{}' to match '{text}'", re.source()),
            offset: None,
        })
    }

    fn group_text(found: &super::Match, index: usize) -> Option<String> {
        found
            .groups
            .get(index)
            .and_then(|group| group.as_ref())
            .map(|units| String::from_utf16_lossy(units))
    }

    fn error_from<T>(result: Result<T, RegexError>, what: &str) -> Result<RegexError, RegexError> {
        result.err().ok_or_else(|| RegexError {
            message: format!("{what} unexpectedly succeeded"),
            offset: None,
        })
    }

    fn matches(pattern: &str, flags: &str, text: &str) -> Result<bool, RegexError> {
        RegExp::compile(pattern, flags)?.test(text)
    }

    #[test]
    fn basic_literals_and_classes() -> Result<(), RegexError> {
        assert_eq!(matched("a+", "", "xxaaay")?.as_deref(), Some("aaa"));
        assert_eq!(matched("a+?", "", "aa")?.as_deref(), Some("a"));
        assert_eq!(matched("^a+?$", "", "aaa")?.as_deref(), Some("aaa"));
        assert_eq!(matched("a|ab", "", "ab")?.as_deref(), Some("a"));
        assert_eq!(matched("ab|a", "", "ab")?.as_deref(), Some("ab"));
        assert_eq!(matched("[a-c]+", "", "xxbcdy")?.as_deref(), Some("bc"));
        assert_eq!(matched("\\d{2,4}", "", "a12345")?.as_deref(), Some("1234"));
        assert_eq!(matched("colou?r", "", "color")?.as_deref(), Some("color"));
        assert_eq!(matched("a*", "", "")?.as_deref(), Some(""));
        assert_eq!(matched("(a*)*", "", "aaa")?.as_deref(), Some("aaa"));
        assert!(RegExp::compile("(", "").is_err());
        Ok(())
    }

    #[test]
    fn captures_and_backreference() -> Result<(), RegexError> {
        let re = RegExp::compile("(a+)(b+)", "")?;
        let found = re.exec("aaab", 0)?.ok_or_else(|| RegexError {
            message: "expected a match".to_owned(),
            offset: None,
        })?;
        assert_eq!(found.groups.len(), 3);
        assert_eq!(
            found
                .groups
                .get(1)
                .and_then(|group| group.as_ref())
                .map(|units| { String::from_utf16_lossy(units) })
                .as_deref(),
            Some("aaa")
        );
        assert_eq!(
            found
                .groups
                .get(2)
                .and_then(|group| group.as_ref())
                .map(|units| { String::from_utf16_lossy(units) })
                .as_deref(),
            Some("b")
        );
        assert_eq!(re.engine_kind(), EngineKind::Linear);

        let back = RegExp::compile("(a+)\\1", "")?;
        assert_eq!(back.engine_kind(), EngineKind::Backtrack);
        assert_eq!(matched("(a+)\\1", "", "aaaa")?.as_deref(), Some("aaaa"));
        assert_eq!(matched("(a+)\\1", "", "aaa")?.as_deref(), Some("aa"));
        assert_eq!(matched("(a+)\\1", "", "a")?, None);
        Ok(())
    }

    #[test]
    fn capture_spans_in_both_engines() -> Result<(), RegexError> {
        let linear = RegExp::compile("(a+)(b+)", "")?;
        assert_eq!(linear.engine_kind(), EngineKind::Linear);
        let found = require_exec(&linear, "xaaabbc")?;
        assert_eq!(
            found.group_spans,
            vec![Some((1, 6)), Some((1, 4)), Some((4, 6))]
        );
        assert_eq!(group_text(&found, 0).as_deref(), Some("aaabb"));
        assert_eq!(group_text(&found, 1).as_deref(), Some("aaa"));
        assert_eq!(group_text(&found, 2).as_deref(), Some("bb"));
        assert_eq!(found.groups.len(), found.group_spans.len());

        let backtrack = RegExp::compile("(a+)\\1", "")?;
        assert_eq!(backtrack.engine_kind(), EngineKind::Backtrack);
        let found = require_exec(&backtrack, "aaaa")?;
        assert_eq!(found.group_spans, vec![Some((0, 4)), Some((0, 2))]);
        assert_eq!(group_text(&found, 1).as_deref(), Some("aa"));

        let unicode = RegExp::compile("(.)(😀)", "u")?;
        let found = require_exec(&unicode, "x😀")?;
        assert_eq!(
            found.group_spans,
            vec![Some((0, 3)), Some((0, 1)), Some((1, 3))]
        );
        assert_eq!(
            found.groups.first().and_then(|g| g.as_ref()).map(Vec::len),
            Some(3)
        );

        let indices = RegExp::compile("(a)", "d")?;
        let found = require_exec(&indices, "xa")?;
        assert_eq!(found.group_spans, vec![Some((1, 2)), Some((1, 2))]);
        Ok(())
    }

    #[test]
    fn nested_optional_and_lookaround_capture_spans() -> Result<(), RegexError> {
        let nested = RegExp::compile("(a(b)?c)", "")?;
        let found = require_exec(&nested, "ac")?;
        assert_eq!(found.group_spans, vec![Some((0, 2)), Some((0, 2)), None]);
        assert_eq!(group_text(&found, 1).as_deref(), Some("ac"));
        assert_eq!(group_text(&found, 2), None);

        let optional = RegExp::compile("(a)?b", "")?;
        let found = require_exec(&optional, "b")?;
        assert_eq!(found.group_spans, vec![Some((0, 1)), None]);
        assert_eq!(group_text(&found, 1), None);

        let lookahead = RegExp::compile("(?=(a+))a", "")?;
        let found = require_exec(&lookahead, "aa")?;
        assert_eq!(found.group_spans, vec![Some((0, 1)), Some((0, 2))]);
        assert_eq!(group_text(&found, 1).as_deref(), Some("aa"));

        let lookbehind = RegExp::compile("(?<=(a))b", "")?;
        let found = require_exec(&lookbehind, "ab")?;
        assert_eq!(found.group_spans, vec![Some((1, 2)), Some((0, 1))]);
        assert_eq!(group_text(&found, 1).as_deref(), Some("a"));

        let negative = RegExp::compile("(?!(a))b", "")?;
        let found = require_exec(&negative, "b")?;
        assert_eq!(found.group_spans, vec![Some((0, 1)), None]);
        Ok(())
    }

    #[test]
    fn named_captures_metadata_and_backreferences() -> Result<(), RegexError> {
        let re = RegExp::compile(r"(?<year>\d{4})-(?<month>\d{2})", "")?;
        assert_eq!(re.group_count(), 2);
        assert_eq!(re.group_index("year"), Some(1));
        assert_eq!(re.group_index("month"), Some(2));
        assert_eq!(re.group_index("missing"), None);
        assert_eq!(re.named_groups().len(), 2);
        assert_eq!(re.named_groups()[0].name, "year");
        assert_eq!(re.named_groups()[1].name, "month");
        let found = require_exec(&re, "in 2025-12 or later")?;
        assert_eq!(
            found.group_spans,
            vec![Some((3, 10)), Some((3, 7)), Some((8, 10))]
        );

        let back = RegExp::compile(r"(?<word>a+)\k<word>", "")?;
        assert_eq!(back.engine_kind(), EngineKind::Backtrack);
        assert_eq!(
            matched(r"(?<word>a+)\k<word>", "", "aaaa")?.as_deref(),
            Some("aaaa")
        );
        assert_eq!(
            matched(r"(?<word>a+)\k<word>", "", "aaab")?.as_deref(),
            Some("aa")
        );
        assert_eq!(matched(r"(?<word>a+)\k<word>", "", "ab")?, None);

        let forward = RegExp::compile(r"\k<later>(?<later>a)", "")?;
        assert_eq!(forward.engine_kind(), EngineKind::Backtrack);
        let found = require_exec(&forward, "a")?;
        assert_eq!(found.group_spans, vec![Some((0, 1)), Some((0, 1))]);

        let numbered = RegExp::compile(r"(x)(?<why>y)\2", "")?;
        assert_eq!(numbered.group_index("why"), Some(2));
        assert_eq!(
            matched(r"(x)(?<why>y)\2", "", "xyy")?.as_deref(),
            Some("xyy")
        );
        Ok(())
    }

    #[test]
    fn unicode_and_escaped_capture_names() -> Result<(), RegexError> {
        let direct = RegExp::compile("(?<π>x)", "")?;
        assert_eq!(direct.group_index("π"), Some(1));
        let astral = RegExp::compile("(?<𝐴>x)", "")?;
        assert_eq!(astral.group_index("𝐴"), Some(1));

        let braced = RegExp::compile(r"(?<\u{1D434}>x)", "")?;
        assert_eq!(braced.group_index("𝐴"), Some(1));
        let surrogate_pair = RegExp::compile(r"(?<\uD835\uDC34>x)", "")?;
        assert_eq!(surrogate_pair.group_index("𝐴"), Some(1));

        let escaped = RegExp::compile(r"(?<\u0061>x)\k<\u0061>", "")?;
        assert_eq!(escaped.group_index("a"), Some(1));
        assert_eq!(
            matched(r"(?<\u0061>x)\k<\u0061>", "", "xx")?.as_deref(),
            Some("xx")
        );
        Ok(())
    }

    #[test]
    fn malformed_unknown_and_duplicate_names_are_syntax_errors() -> Result<(), RegexError> {
        for pattern in [
            r"(?<>a)",
            r"(?<1a>a)",
            r"(?<a*a>)",
            r"(?<a)",
            r"(?<\u0061",
            r"(?<\u{110000}>a)",
            r"(?<\uD800>a)",
            r"(?<a>x)\k<b>",
            r"(?<a>x)(?<a>y)",
            r"(?<\u0061>x)(?<a>y)",
        ] {
            assert!(
                RegExp::compile(pattern, "").is_err(),
                "pattern unexpectedly compiled: {pattern}"
            );
        }
        // ECMA-262 B.1.4 — a bare `\k<name>` form is literal text, not an
        // error, when the pattern declares no named groups at all.
        assert!(RegExp::compile(r"\k<a>", "").is_ok());
        assert!(RegExp::compile(r"(?<a>x)\k<b>", "").is_err());
        let duplicate = error_from(RegExp::compile(r"(?<a>x)(?<a>y)", ""), "compile")?;
        assert!(duplicate.message.contains("duplicate capture group name"));
        let across = RegExp::compile(r"(?<a>x)|(?<a>y)", "")?;
        assert_eq!(across.named_groups().len(), 2);
        let unknown = error_from(RegExp::compile(r"(?<a>x)\k<b>", ""), "compile")?;
        assert!(unknown.message.contains("unknown capture group name"));
        Ok(())
    }

    #[test]
    fn duplicate_names_resolve_to_the_participating_capture() -> Result<(), RegexError> {
        // ECMA-262 §22.2.1.1 Note 2 and the duplicate-named-groups proposal:
        // a name may repeat across disjoint alternatives, and both `\k<name>`
        // and the result's `groups` object follow whichever capture took part.
        let alternation = RegExp::compile(r"(?<x>a)|(?<x>b)", "")?;
        let found = require_exec(&alternation, "bab")?;
        assert_eq!(group_text(&found, 1), None);
        assert_eq!(group_text(&found, 2).as_deref(), Some("b"));
        assert_eq!(alternation.named_groups().len(), 2);

        let backref = RegExp::compile(r"(?:(?<x>a)|(?<x>b))\k<x>", "")?;
        assert_eq!(
            group_text(&require_exec(&backref, "aa")?, 1).as_deref(),
            Some("a")
        );
        let found = require_exec(&backref, "bb")?;
        assert_eq!(group_text(&found, 1), None);
        assert_eq!(group_text(&found, 2).as_deref(), Some("b"));
        assert_eq!(backref.exec("ab", 0)?, None);

        // Three-way alternation, one of them capture-free: the reference to the
        // duplicated name matches empty when no such capture participated.
        assert_eq!(
            matched(r"^(?:(?<a>x)|(?<a>y)|z)\k<a>$", "", "z")?.as_deref(),
            Some("z")
        );
        assert_eq!(matched(r"^(?:(?<a>x)|(?<a>y)|z)\k<a>$", "", "zz")?, None);

        // The reference inside a repetition reads the participating capture of
        // the current iteration, so the previous iteration's value is gone.
        assert_eq!(
            matched(r"(?:(?:(?<x>a)|(?<x>b))\k<x>){2}", "", "aabb")?.as_deref(),
            Some("aabb")
        );
        assert_eq!(
            matched(r"(?:(?:(?<x>a)|(?<x>b))\k<x>){2}", "", "abab")?,
            None
        );
        Ok(())
    }

    #[test]
    fn incompatible_duplicate_names_stay_syntax_errors() -> Result<(), RegexError> {
        // The name must be unique inside one alternative: the two disjunctions
        // below can both participate in a single match.
        for pattern in [
            r"(?:(?<x>a)|(?<x>b))(?:(?<x>c)|(?<x>d))",
            r"(?<x>a)(?:(?<x>b)|c)",
            r"(?:(?<x>a)|b)(?<x>c)",
        ] {
            let error = error_from(RegExp::compile(pattern, ""), pattern)?;
            assert!(error.message.contains("duplicate capture group name"));
        }
        // Disjoint alternatives, including a nested disjunction, are legal.
        assert!(RegExp::compile(r"(?<x>a)|(?:(?<x>b)|(?<x>c))", "").is_ok());
        assert!(RegExp::compile(r"(?<x>a)|(?<x>b)|(?<x>c)", "").is_ok());
        Ok(())
    }

    #[test]
    fn repeated_quantifier_iterations_clear_their_captures() -> Result<(), RegexError> {
        // ECMA-262 §22.2.2.3 RepeatMatcher step 4: an iteration starts from a
        // copy of the incoming captures with the body's captures cleared, so a
        // capture that did not participate in the last iteration is undefined.
        let re = RegExp::compile("(z)((a+)?(b+)?(c))*", "")?;
        let found = require_exec(&re, "zaacbbbcac")?;
        assert_eq!(group_text(&found, 0).as_deref(), Some("zaacbbbcac"));
        assert_eq!(group_text(&found, 1).as_deref(), Some("z"));
        assert_eq!(group_text(&found, 2).as_deref(), Some("ac"));
        assert_eq!(group_text(&found, 3).as_deref(), Some("a"));
        // `(b+)` matched "bbb" two iterations ago and must not survive.
        assert_eq!(group_text(&found, 4), None);
        assert_eq!(group_text(&found, 5).as_deref(), Some("c"));
        Ok(())
    }

    #[test]
    fn optional_empty_iterations_are_discarded() -> Result<(), RegexError> {
        // RepeatMatcher step 2.a: an optional iteration that consumed nothing
        // fails, so its captures are discarded (step 11 restores the
        // pre-iteration state) — even when the body is a lookahead.
        let optional = RegExp::compile("(?:(?=(abc)))?a", "")?;
        let found = require_exec(&optional, "abc")?;
        assert_eq!(group_text(&found, 0).as_deref(), Some("a"));
        assert_eq!(group_text(&found, 1), None);

        let braced = RegExp::compile("(?:(?=(abc))){0,1}a", "")?;
        assert_eq!(group_text(&require_exec(&braced, "abc")?, 1), None);

        // A mandatory minimum keeps the capture: the iteration is not optional.
        let mandatory = RegExp::compile("(?:(?=(abc))){1,1}a", "")?;
        assert_eq!(
            group_text(&require_exec(&mandatory, "abc")?, 1).as_deref(),
            Some("abc")
        );
        assert_eq!(
            group_text(&require_exec(&mandatory, "abc")?, 0).as_deref(),
            Some("a")
        );

        // The discarded empty iteration still lets the body backtrack into a
        // consuming alternative; `a?` empty plus `b??` consuming "b" is the
        // only way to satisfy the second iteration of the star.
        assert_eq!(matched("(a?b??)*", "", "ab")?.as_deref(), Some("ab"));
        assert_eq!(matched("(?:a*)*", "", "aaa")?.as_deref(), Some("aaa"));
        // A minimum that the body can only satisfy with empty iterations still
        // terminates (and does not loop the counter).
        assert_eq!(matched("(?:a?){1000000}", "", "")?.as_deref(), Some(""));
        Ok(())
    }

    #[test]
    fn lookbehind_backreference_reads_the_prefix() -> Result<(), RegexError> {
        // Spec: ECMA-262 §22.2.2.3 Assertion :: (?<=Disjunction) matched with
        // -1 as the direction. A backward backreference compares the captured
        // text against the input before the assertion position, so the
        // repetition's remaining-input estimate must count the prefix.
        assert_eq!(
            matched(r"^(f)oo(?<=^\1o+)$", "", "foo")?.as_deref(),
            Some("foo")
        );
        assert_eq!(
            matched(r"^(f)oo(?<=^\1o+)$", "i", "foo")?.as_deref(),
            Some("foo")
        );
        assert_eq!(
            matched(r"(?<=^abc)def", "", "abcdef")?.as_deref(),
            Some("def")
        );
        // Three prefix code units, none in [a-c]: the assertion cannot hold.
        assert_eq!(matched(r"(?<=^[^a-c]{3})def", "", "abcdef")?, None);
        assert_eq!(
            matched(r"(?<=^[a-c]{3})def", "", "abcdef")?.as_deref(),
            Some("def")
        );
        Ok(())
    }

    #[test]
    fn validation_entry_point_matches_compile_syntax() -> Result<(), RegexError> {
        RegExp::validate(r"(?<ok>a+)\k<ok>", "")?;
        let compile_error = error_from(RegExp::compile(r"(?<bad", ""), "compile")?;
        let validate_error = error_from(RegExp::validate(r"(?<bad", ""), "validate")?;
        assert_eq!(compile_error, validate_error);
        assert!(RegExp::validate("a", "ii").is_err());
        assert!(RegExp::validate("a", "v").is_ok());
        assert!(RegExp::validate("a", "uv").is_err());
        assert!(RegExp::validate("a", "vu").is_err());
        Ok(())
    }

    #[test]
    fn ecma262_canonicalization_cases() -> Result<(), RegexError> {
        assert!(!matches("k", "i", "\u{212A}")?);
        assert!(matches("k", "iu", "\u{212A}")?);
        assert!(matches("s", "iu", "ſ")?);
        assert!(matches("ω", "i", "Ω")?);
        assert!(!matches("ω", "i", "\u{2126}")?);
        assert!(matches("ω", "iu", "\u{2126}")?);
        assert!(!matches("ß", "i", "ẞ")?);
        assert!(matches("ß", "iu", "ẞ")?);

        assert!(!matches(r"[a-z]", "i", "\u{212A}")?);
        assert!(!matches(r"[a-z]", "i", "ſ")?);
        assert!(matches(r"[a-z]", "iu", "\u{212A}")?);
        assert!(matches(r"[a-z]", "iu", "ſ")?);
        for text in ["E", "F", "e", "f"] {
            assert!(matches(r"[E-F]", "i", text)?, "[E-F]/i should match {text}");
        }
        assert!(!matches(r"[E-F]", "i", "g")?);
        for text in ["[", "\\", "]", "^", "_", "`"] {
            assert!(matches(r"[E-f]", "i", text)?, "[E-f]/i should match {text}");
        }

        assert!(!matches(r"\w", "u", "é")?);
        assert!(matches(r"\w", "iu", "ſ")?);
        assert!(matches(r"\w", "iu", "\u{212A}")?);

        let astral_backref = matched("(𐐀)\\1", "iu", "𐐀𐐨")?;
        assert_eq!(astral_backref.as_deref(), Some("𐐀𐐨"));
        assert!(!matches(r"\w", "i", "ſ")?);
        Ok(())
    }

    #[test]
    fn anchors_case_and_lookaround() -> Result<(), RegexError> {
        assert_eq!(matched("^a", "m", "b\na")?.as_deref(), Some("a"));
        // ECMA-262 §22.2.2.3: without `m`, `$` is strict end-of-input — no
        // before-final-newline relaxation (unlike Python or Ruby).
        assert_eq!(matched("a$", "", "a\n")?, None);
        assert_eq!(matched("a$", "", "a")?.as_deref(), Some("a"));
        assert_eq!(matched("a$", "m", "a\n")?.as_deref(), Some("a"));
        assert_eq!(matched("A+", "i", "abA")?.as_deref(), Some("a"));
        assert_eq!(matched("(?=a)a", "", "a")?.as_deref(), Some("a"));
        assert_eq!(matched("(?!a)b", "", "b")?.as_deref(), Some("b"));
        assert_eq!(matched("(?!a)b", "", "a")?, None);
        assert_eq!(matched("(?<=ab)c", "", "abc")?.as_deref(), Some("c"));
        assert_eq!(matched("a(?=b)", "", "ab")?.as_deref(), Some("a"));
        Ok(())
    }

    #[test]
    fn pattern_early_errors_follow_the_unicode_flag() -> Result<(), RegexError> {
        // Annex B permits these shapes in BMP patterns only.
        for (pattern, flags) in [
            (r"{2}", ""),
            (r"{2,}", ""),
            (r"{2,3}", ""),
            (r"(?<=.)?", ""),
            (r"(?<!.)?", ""),
        ] {
            error_from(RegExp::compile(pattern, flags), pattern)?;
        }
        for (pattern, flags) in [
            (r"(?=.)?", "u"),
            (r"(?!.)*", "u"),
            (r"(?<=.){2,3}", "u"),
            (r"(?<!.)+", "u"),
            (r"[\d-a]", "u"),
            (r"[\s-\d]", "u"),
            (r"[%-\d]", "u"),
            (r"[--\d]", "u"),
            (r"(?<a>.)\k", ""),
            (r"\k(?<a>.)", ""),
        ] {
            error_from(RegExp::compile(pattern, flags), pattern)?;
        }
        // Quantifiable lookahead stays legal outside Unicode mode, and `\k`
        // without a `<` is an identity escape when no GroupName exists.
        RegExp::compile(r"(?=a)?a", "")?;
        RegExp::compile(r"\k", "")?;
        Ok(())
    }

    #[test]
    fn nul_and_unbounded_unicode_escapes() -> Result<(), RegexError> {
        // `\0` is the NUL escape in Unicode mode (no backreference exists).
        assert_eq!(matched(r"^\0a$", "u", "\0a")?.as_deref(), Some("\0a"));
        // Leading zeros do not count against the six significant hex digits.
        assert_eq!(
            matched(r"^\u{000000003f}$", "u", "?")?.as_deref(),
            Some("?")
        );
        assert_eq!(
            matched(r"^\u{10ffff}$", "u", "\u{10ffff}")?.as_deref(),
            Some("\u{10ffff}")
        );
        error_from(RegExp::compile(r"\u{110000}", "u"), "out of range")?;
        Ok(())
    }

    #[test]
    fn empty_class_and_unicode_restricted_syntax() -> Result<(), RegexError> {
        // ECMA-262 §22.2.1.1: `ClassRanges` may be empty, so `[]` matches
        // nothing and `[^]` matches any code unit; a `]` cannot be a class atom.
        let empty = RegExp::compile("[]", "")?;
        assert_eq!(empty.exec("", 0)?, None);
        assert_eq!(empty.exec("a", 0)?, None);
        let any = RegExp::compile("[^]", "")?;
        let found = any.exec("a", 0)?.ok_or_else(|| RegexError {
            message: "negated empty class must match".to_owned(),
            offset: None,
        })?;
        assert_eq!((found.start, found.end), (0, 1));
        assert_eq!(RegExp::compile("[]]", "")?.exec("]", 0)?, None);
        // Annex B's `\c` digit extension is not part of the Unicode grammar,
        // and a standalone `}` is a `SyntaxCharacter` there.
        error_from(RegExp::compile(r"[\c0]", "u"), r"[\c0]")?;
        error_from(RegExp::compile("}", "u"), "}")?;
        // Both remain available outside Unicode mode.
        assert_eq!(matched(r"[\c0]", "", "\u{10}")?.as_deref(), Some("\u{10}"));
        assert_eq!(matched("}", "", "}")?.as_deref(), Some("}"));
        Ok(())
    }

    #[test]
    fn unicode_scan_never_starts_inside_a_surrogate_pair() -> Result<(), RegexError> {
        // `\udf06` is a distinct code point from U+1D306, and Unicode-mode
        // scanning may not split the astral character to reach its trailing
        // surrogate (ECMA-262 §22.2.7.3 `AdvanceStringIndex`).
        let units = [0xD834u16, 0xDF06];
        let unicode_re = RegExp::compile(r"\udf06", "u")?;
        assert_eq!(unicode_re.exec_units(&units, 0, false)?, None);
        // The same rule applies when a sticky search begins before the pair.
        let sticky = RegExp::compile(r"\udf06", "yu")?;
        assert_eq!(sticky.exec_units(&units, 0, false)?, None);
        // Without `u` the pattern is a lone code unit and does match at 1, so
        // the change is confined to Unicode mode.
        let bmp = RegExp::compile(r"\udf06", "")?;
        let found = bmp
            .exec_units(&units, 0, false)?
            .ok_or_else(|| RegexError {
                message: "non-unicode lone surrogate must match one code unit".to_owned(),
                offset: None,
            })?;
        assert_eq!((found.start, found.end), (1, 2));
        Ok(())
    }

    #[test]
    fn escaped_lone_surrogate_matches_its_code_unit() -> Result<(), RegexError> {
        // A literal pattern with an unpaired surrogate is compiled from its
        // `\uXXXX` spelling; the atom is the raw code unit.
        let re = RegExp::compile(r"\uD800", "")?;
        let found = re
            .exec_units(&[0xD800], 0, false)?
            .ok_or_else(|| RegexError {
                message: "escaped lone surrogate must match one code unit".to_owned(),
                offset: None,
            })?;
        assert_eq!((found.start, found.end), (0, 1));
        // An identity-escaped surrogate (Annex B) is the same atom as its
        // code-unit escape.
        let escaped = RegExp::compile(r"\uDC00", "")?;
        assert!(escaped.exec_units(&[0xDC00], 0, false)?.is_some());
        Ok(())
    }

    #[test]
    fn catastrophic_nested_quantifier_is_linear() -> Result<(), RegexError> {
        let re = RegExp::compile(r"^(?:a+)+$", "")?;
        assert_eq!(re.engine_kind(), EngineKind::Linear);
        let text = format!("{}b", "a".repeat(32));
        let started = Instant::now();
        let result = re.exec(&text, 0)?;
        let elapsed = started.elapsed();
        assert!(elapsed.as_millis() < 500, "linear engine took {elapsed:?}");
        assert!(result.is_none());

        let captured = RegExp::compile(r"^(a+)+$", "")?;
        assert_eq!(captured.engine_kind(), EngineKind::Linear);
        let started = Instant::now();
        let result = captured.exec(&text, 0)?;
        assert!(started.elapsed().as_millis() < 500);
        assert!(result.is_none());
        assert_eq!(matched(r"^(a+)+$", "", "aaaa")?.as_deref(), Some("aaaa"));
        Ok(())
    }
}

#[cfg(test)]
mod engine_differential {
    use super::{Flags, Match, RegExp, RegexError};
    use crate::backtrack::BacktrackProgram;
    use crate::nfa::Nfa;
    use crate::parse;

    fn exec_both(
        pattern: &str,
        flags_text: &str,
        text: &str,
        from: usize,
        sticky: bool,
    ) -> Result<(Option<Match>, Option<Match>), RegexError> {
        let flags = Flags::parse(flags_text)?;
        let parsed = parse::parse(pattern, flags)?;
        let Some(nfa) = Nfa::compile(&parsed.node, flags, parsed.groups) else {
            return Ok((None, None));
        };
        let backtrack =
            BacktrackProgram::compile(&parsed.node, flags, parsed.groups, &parsed.named_refs)?;
        let units: Vec<u16> = text.encode_utf16().collect();
        let linear = nfa.exec(&units, from, sticky)?;
        let back = backtrack.exec(&units, from, sticky)?;
        Ok((linear, back))
    }

    #[test]
    fn linear_and_backtracker_agree_on_supported_patterns() -> Result<(), RegexError> {
        let patterns = [
            "a",
            "a|ab",
            "ab|a",
            "a*",
            "a+",
            "a+?",
            "a*?b",
            "(a|b)+",
            "(a+)(b+)",
            "^(a+)+$",
            "^(a|aa)+$",
            "(?:a?b??)*",
            "(a(b)?c)",
            "(a)?b",
            "(?=(a+))a",
            "(?<=^(a))b",
            "(?<=^a)b",
            "(?!(a))b",
            "(?<=(a))b",
            "(?<=^[a-c]{2})c",
            "^(ab)+$",
            "a{0,3}",
            "a{2,3}?",
            "a{2}",
            "(?:ab){1,3}",
            r"[a-c]+",
            r"[^a-c]+",
            r"[\d\w\s]+",
            r"[a-zA-Z0-9_]+",
            r"[za]+",
            r"\D+",
            r"\S+",
            r"\W+",
            r"^[^🧡]$",
            r"(.)(😀)",
            r"\b\w+\b",
            r"^\w+$",
            r"(?i:a+)",
            r"(?i:[a-z]+)",
            r"(?i:[E-f]+)",
            r"(?s:.)+",
            r"(?m:^a$)",
            r"(?i-m:a)+",
            r"(?=(?=a)a)a",
            r"(?!(?!a))a",
            r"(?<=(a+))b",
            r"(?:(?=(a))a)+",
            r"(?:a|b)*?c",
            r"(a+?)(b*)",
            r"(?:ab|a)+",
            r"[]",
            r"[^]",
            r"\cA",
            "a.",
            "a.*?b",
            "(?:|a)b",
            "()a",
            "(a*)*b",
        ];
        let texts = [
            "", "a", "b", "ab", "ba", "aaa", "aab", "abc", "abab", "xaaay", "\n", "a\nb", "a\r\n",
            "😀", "x😀y", "🧡", "Aa", "ſ", "zaz", "123", "  a\t",
        ];
        let flag_sets = ["", "m", "s", "i", "u", "iu", "y", "d"];
        for pattern in patterns {
            for flags in flag_sets {
                let Ok(parsed_flags) = Flags::parse(flags) else {
                    continue;
                };
                if parse::parse(pattern, parsed_flags).is_err() {
                    continue;
                }
                for text in texts {
                    for sticky in [false, true] {
                        for from in [0, 1, text.encode_utf16().count()] {
                            let (linear, back) = exec_both(pattern, flags, text, from, sticky)?;
                            assert_eq!(
                                linear, back,
                                "pattern /{pattern}/{flags} on {text:?} from {from} sticky={sticky}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn compiled_patterns_execute_through_public_api() -> Result<(), RegexError> {
        for (pattern, flags, text) in [
            ("(a+)\\1", "", "aaaa"),
            (r"(?<word>a+)\k<word>", "", "aaaa"),
            (r"(?:(?<x>a)|(?<x>b))\k<x>", "", "bb"),
            (r"^(a+)\1$", "", "aaaaaaaa"),
            (r"(?<=^abc)def", "", "abcdef"),
            (r"^(?:a){20,40}$", "", "aaaaaaaaaaaaaaaaaaaa"),
        ] {
            let re = RegExp::compile(pattern, flags)?;
            assert!(
                re.exec(text, 0)?.is_some(),
                "/{pattern}/{flags} on {text:?}"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod astral_search_probe {
    use super::{RegExp, RegexError};

    #[test]
    fn unicode_search_never_starts_inside_a_surrogate_pair() -> Result<(), RegexError> {
        // A negated astral class cannot match the low surrogate half of the
        // very code point it excludes: a `u` scan only starts at code point
        // boundaries (ECMA-262 §22.2.2.2).
        assert_eq!(matched(r"^[^🧡]", "u", "🧡")?, None);
        assert_eq!(matched(r"[^🧡]$", "u", "🧡")?, None);
        assert_eq!(matched(r"^[^👍]$", "u", "👍")?, None);
        assert_eq!(matched(r"^[^🧡]", "u", "x")?.as_deref(), Some("x"));
        Ok(())
    }

    #[test]
    fn unicode_class_escape_allows_escaped_hyphen_only_inside_class() -> Result<(), RegexError> {
        // Spec: ECMA-262 §22.2.1 `ClassEscape[+UnicodeMode] :: -`.
        assert_eq!(
            matched(r"^[a-z\-]+$", "u", "foo-bar")?.as_deref(),
            Some("foo-bar")
        );
        assert_eq!(matched(r"[\-]", "u", "-")?.as_deref(), Some("-"));
        assert!(
            RegExp::compile(r"\-", "u").is_err(),
            "escaped hyphen outside a character class remains an invalid escape in /u"
        );
        Ok(())
    }

    fn matched(pattern: &str, flags: &str, text: &str) -> Result<Option<String>, RegexError> {
        let re = RegExp::compile(pattern, flags)?;
        Ok(re.exec(text, 0)?.and_then(|found| {
            found
                .groups
                .first()
                .and_then(|group| group.as_ref())
                .map(|units| String::from_utf16_lossy(units))
        }))
    }
}

#[cfg(test)]
mod nesting_limits {
    use super::{RegExp, RegexError};

    fn nested(open: &str, middle: &str, close: &str, depth: usize) -> String {
        format!("{}{middle}{}", open.repeat(depth), close.repeat(depth))
    }

    #[test]
    fn a_pattern_nested_past_the_stack_is_refused_as_such() {
        for (open, middle, close, flags) in [
            ("(", "a", ")", ""),
            ("(?:", "a", ")", ""),
            ("(?:", "a", ")*", ""),
            ("(?=", "a", ")", ""),
            ("(?<!", "a", ")", ""),
            ("(?:a|", "b", ")", ""),
            ("[", "a", "]", "v"),
        ] {
            let pattern = nested(open, middle, close, 100_000);
            assert!(
                matches!(RegExp::compile(&pattern, flags), Err(error) if error.is_stack_exhausted()),
                "{open}"
            );
        }
        assert!(matches!(RegExp::compile("(", ""), Err(error) if !error.is_stack_exhausted()));
    }

    #[test]
    fn a_pattern_nested_as_real_patterns_nest_still_matches() -> Result<(), RegexError> {
        for pattern in [
            nested("(", "a", ")", 24),
            nested("(?:x|", "a", ")", 24),
            nested("(?:", "a", ")?", 24),
            format!("(b)?{}", nested("(?:\\1", "a", ")", 24)),
        ] {
            assert!(RegExp::compile(&pattern, "")?.test("a")?, "{pattern}");
        }
        Ok(())
    }
}
