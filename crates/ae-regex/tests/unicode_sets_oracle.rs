//! Differential conformance tests for `v` mode. Every expectation in the table
//! was produced by Node.js (V8) as the oracle; cases where V8 is known to
//! deviate from the spec text are not included here.

use ae_regex::{RegExp, RegexError};

fn matched(pattern: &str, flags: &str, text: &str) -> Result<Option<String>, RegexError> {
    let re = RegExp::compile(pattern, flags)?;
    let Some(found) = re.exec(text, 0)? else {
        return Ok(None);
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let slice = units.get(found.start..found.end).unwrap_or(&[]);
    Ok(Some(String::from_utf16_lossy(slice)))
}

/// `(pattern, flags, input, oracle match text)` — `None` means no match.
const ORACLE: &[(&str, &str, &str, Option<&str>)] = &[
    (r"[\q{ab|a}]", "v", "ab", Some("ab")),
    (r"[\q{ab|a}]", "v", "a", Some("a")),
    (r"\p{RGI_Emoji}", "v", "😀", Some("😀")),
    (r"\p{RGI_Emoji}", "v", "©\u{FE0F}", Some("©\u{FE0F}")),
    (r"\p{RGI_Emoji}", "v", "©", None),
    (r"\p{RGI_Emoji_ZWJ_Sequence}", "v", "👨‍👩‍👧‍👦", Some("👨‍👩‍👧‍👦")),
    // After subtracting the full modifier sequence, the bare base emoji still
    // matches because it is a Basic_Emoji.
    (r"[\p{RGI_Emoji}--\q{👍🏽}]", "v", "👍🏽", Some("👍")),
    (r"[\p{RGI_Emoji}--\q{👍🏽}]", "v", "👍", Some("👍")),
    (r"[\q{👍🏽}&&\p{RGI_Emoji}]", "v", "👍🏽", Some("👍🏽")),
    (r"[\w--_]", "v", "_", None),
    (r"[\w--_]", "v", "a", Some("a")),
    (r"[^\d]", "v", "a", Some("a")),
    (r"[^\d]", "v", "5", None),
    (r"[^\d]", "v", "😀", Some("😀")),
    (r"[\S]", "v", "x", Some("x")),
    (r"[\D]", "v", "x", Some("x")),
    (r"[\W]", "v", "!", Some("!")),
    (r"[[a-z]&&[^aeiou]]", "v", "e", None),
    (r"[[a-z]&&[^aeiou]]", "v", "b", Some("b")),
    (r"[\p{Lu}]", "vi", "a", Some("a")),
    (r"[\p{Lu}]", "v", "a", None),
    (r"[\p{Lu}]", "v", "A", Some("A")),
    (r"\p{scx=Latin}", "v", "a", Some("a")),
    (r"\p{sc=Latin}", "v", "a", Some("a")),
    (r"[\q{abc|ab|a}]+", "v", "abcab", Some("abcab")),
    (r"x[\q{}]y", "v", "xy", Some("xy")),
    (r"[\q{}]", "v", "", Some("")),
    (r"(?<=[\q{😀}])x", "v", "😀x", Some("x")),
    (r"[\q{🇺🇸}]", "v", "🇺🇸", Some("🇺🇸")),
    // The keycap sequence is not a Basic_Emoji.
    (r"[\p{Basic_Emoji}]", "v", "#\u{FE0F}\u{20E3}", None),
    (
        r"\p{Emoji_Keycap_Sequence}",
        "v",
        "#\u{FE0F}\u{20E3}",
        Some("#\u{FE0F}\u{20E3}"),
    ),
    (r"[^\q{a}]", "v", "b", Some("b")),
    (r"[^\q{a}]", "v", "a", None),
    (r"[\q{ab\-cd}]", "v", "ab-cd", Some("ab-cd")),
    (r"\p{Changes_When_Casefolded}", "v", "A", Some("A")),
    (r"\p{Emoji_Presentation}", "v", "😀", Some("😀")),
    (r"\p{Emoji_Presentation}", "v", "©", None),
    (r"\p{Extended_Pictographic}", "v", "😀", Some("😀")),
    (r"[\u{1F600}-\u{1F64F}]", "v", "😀", Some("😀")),
    (r"\p{gc=Nd}", "v", "5", Some("5")),
    (r"\p{gc=N}", "v", "5", Some("5")),
    (r"\p{Hex}", "v", "f", Some("f")),
    (r"[\x41-\x5A]", "v", "A", Some("A")),
    (r"\cA", "v", "\u{1}", Some("\u{1}")),
    (r"[\cA]", "v", "\u{1}", Some("\u{1}")),
];

#[test]
fn node_oracle_expectations() -> Result<(), RegexError> {
    for &(pattern, flags, input, expected) in ORACLE {
        let got = matched(pattern, flags, input)?;
        assert_eq!(
            got.as_deref(),
            expected,
            "pattern /{pattern}/{flags} on {input:?}: oracle {expected:?}, got {got:?}"
        );
    }
    Ok(())
}

#[test]
fn ranges_cannot_be_operation_operands() {
    // Both rejected by V8: a range is not a valid `&&`/`--` operand.
    assert!(RegExp::validate("[a-z&&[^aeiou]]", "v").is_err());
    assert!(RegExp::validate(r"[\u{1F600}-\u{1F64F}--😀]", "v").is_err());
    assert!(RegExp::validate("[[a-z]&&[^aeiou]]", "v").is_ok());
}
