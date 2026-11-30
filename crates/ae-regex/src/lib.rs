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
//! Spec: ECMA-262 (16th edition, 2025) §22.2 (`RegExp`), §22.2.2 (pattern grammar),
//! and Annex B.1.4 (legacy octal escapes in non-unicode patterns).
//!
//! Patterns without backreferences run on a prioritized NFA whose failure states are
//! memoized by `(state, input index)`, so nested quantifiers such as `(?:a+)+` are
//! linear in the input. Patterns with backreferences use an explicit-stack backtracker.
//! Neither engine recurses on the Rust call stack per input character.

mod ast;
mod backtrack;
mod nfa;
mod parse;
mod text;

use std::fmt;

pub use ast::Node;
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
    /// `y`
    pub sticky: bool,
    /// `d` — accepted. Match indices are the capture spans already returned.
    pub has_indices: bool,
}

impl Flags {
    /// Parses a flags string.
    ///
    /// # Errors
    /// Duplicate or unknown flags.
    pub fn parse(text: &str) -> Result<Self, RegexError> {
        let mut flags = Self {
            global: false,
            ignore_case: false,
            multiline: false,
            dot_all: false,
            unicode: false,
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
        Ok(flags)
    }
}

/// One successful match. Indices are UTF-16 code units into the searched text.
/// Group 0 is the full match. Missing optional groups are `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Start code unit of the full match.
    pub start: usize,
    /// End code unit (exclusive) of the full match.
    pub end: usize,
    /// Capture slots, including group 0.
    pub groups: Vec<Option<Vec<u16>>>,
}

impl RegExp {
    /// Compiles `pattern` with `flags`.
    ///
    /// Spec: ECMA-262 §22.2.3.2 `RegExpCreate` / §22.2.2 pattern grammar.
    ///
    /// # Errors
    /// Returns [`RegexError`] for a syntax error. Does not panic.
    pub fn compile(pattern: &str, flags: &str) -> Result<Self, RegexError> {
        let flags = Flags::parse(flags)?;
        let parsed = parse::parse(pattern, flags)?;
        let groups = parsed.groups;
        let engine = if parsed.has_backref {
            Engine::Backtrack(BacktrackProgram::compile(&parsed.node, flags, groups)?)
        } else if let Some(nfa) = Nfa::compile(&parsed.node, flags, groups) {
            Engine::Linear(nfa)
        } else {
            Engine::Backtrack(BacktrackProgram::compile(&parsed.node, flags, groups)?)
        };
        Ok(Self {
            source: pattern.to_owned(),
            flags,
            engine,
            groups,
        })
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
    fn anchors_case_and_lookaround() -> Result<(), RegexError> {
        assert_eq!(matched("^a", "m", "b\na")?.as_deref(), Some("a"));
        assert_eq!(matched("a$", "", "a\n")?.as_deref(), Some("a"));
        assert_eq!(matched("a$", "", "a\n\n")?, None);
        assert_eq!(matched("A+", "i", "abA")?.as_deref(), Some("a"));
        assert_eq!(matched("(?=a)a", "", "a")?.as_deref(), Some("a"));
        assert_eq!(matched("(?!a)b", "", "b")?.as_deref(), Some("b"));
        assert_eq!(matched("(?!a)b", "", "a")?, None);
        assert_eq!(matched("(?<=ab)c", "", "abc")?.as_deref(), Some("c"));
        assert_eq!(matched("a(?=b)", "", "ab")?.as_deref(), Some("a"));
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
