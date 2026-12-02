//! Integration tests for the ECMA-262 `v` (`unicodeSets`) flag and `\p` property
//! escapes. Expected behaviors were checked against the ECMA-262 grammar and
//! semantics (§22.2.1, §22.2.2) and against Node.js/JavaScriptCore as oracles.
//! Where the spec text and V8 disagree (length-one `\q` strings under `i`,
//! fixed in V8 as bug 571793422), the spec behavior is enforced here.

use ae_regex::{RegExp, RegexError};

fn valid(pattern: &str, flags: &str) -> bool {
    RegExp::validate(pattern, flags).is_ok()
}

fn test(pattern: &str, flags: &str, text: &str) -> Result<bool, RegexError> {
    RegExp::compile(pattern, flags)?.test(text)
}

fn matched(pattern: &str, flags: &str, text: &str) -> Result<Option<String>, RegexError> {
    let re = RegExp::compile(pattern, flags)?;
    let Some(found) = re.exec(text, 0)? else {
        return Ok(None);
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let slice = units.get(found.start..found.end).unwrap_or(&[]);
    Ok(Some(String::from_utf16_lossy(slice)))
}

// ===== flags =====

#[test]
fn flags_v_accepted_and_uv_rejected() {
    assert!(valid("a", "v"));
    assert!(valid("a", "iv"));
    assert!(!valid("a", "uv"));
    assert!(!valid("a", "vu"));
    assert!(!valid("a", "vv"));
    let Ok(re) = RegExp::compile("a", "v") else {
        return;
    };
    assert!(re.flags().unicode_sets);
    assert!(!re.flags().unicode);
}

// ===== basic class syntax in v mode =====

#[test]
fn v_basic_class_semantics() -> Result<(), RegexError> {
    assert!(test("[a-c]", "v", "b")?);
    assert!(!test("[a-c]", "v", "d")?);
    assert!(test("[abc]", "v", "b")?);
    assert!(!test("[]", "v", "a")?);
    assert!(test("[^]", "v", "a")?);
    assert!(test("[^]", "v", "\n")?);
    assert!(!test("[^a]", "v", "a")?);
    assert!(test("[^a]", "v", "b")?);
    // Astral input matches as one code point in unicode mode.
    assert_eq!(matched("[^a]", "v", "😀")?, Some("😀".to_owned()));
    assert!(test(r"[\u{1F600}]", "v", "😀")?);
    assert!(test(r"[\uD83D\uDE00]", "v", "😀")?);
    assert!(test(r"[\b]", "v", "\u{8}")?);
    assert!(test(r"[\-]", "v", "-")?);
    assert!(test(r"[\--z]", "v", "m")?);
    assert!(test(r"[\--z]", "v", "-")?);
    Ok(())
}

#[test]
fn v_class_syntax_errors() {
    for pattern in [
        "[z-a]", "[a-b-c]", "[a-]", "[-a]", "[(]", "[{]", "[}]", "[/]", "[|]", "[a&&&b]", "[a&&]",
        "[&&a]", "[--]", r"[\q{]", r"[\ ]",
    ] {
        assert!(!valid(pattern, "v"), "expected error: {pattern}");
    }
    // Out-of-order range is an error even when the endpoint is escaped.
    assert!(!valid(r"[a-\-]", "v"));
}

// ===== set operations =====

#[test]
fn v_set_operations_match() -> Result<(), RegexError> {
    assert!(test(r"[\w&&\d]", "v", "5")?);
    assert!(!test(r"[\w&&\d]", "v", "a")?);
    assert!(test(r"[\w--\d]", "v", "a")?);
    assert!(!test(r"[\w--\d]", "v", "5")?);
    assert!(!valid("[a-b&&c]", "v"));
    assert!(!valid("[a&&b-c]", "v"));
    assert!(!valid("[ab&&c]", "v"));
    assert!(!valid("[a&&bc]", "v"));
    assert!(!valid("[a--b&&c]", "v"));
    assert!(!valid("[a&&b--c]", "v"));
    assert!(valid("[a&&b&&c]", "v"));
    assert!(valid("[a--b--c]", "v"));
    assert!(!valid("[a-c--b]", "v"));
    assert!(test("[[a-c]--b]", "v", "a")?);
    assert!(!test("[[a-c]--b]", "v", "b")?);
    assert!(test("[[a-c]--[bc]]", "v", "a")?);
    assert!(!test("[[a-c]--[bc]]", "v", "c")?);
    Ok(())
}

#[test]
fn v_nested_classes() -> Result<(), RegexError> {
    assert!(test("[[ab]c]", "v", "b")?);
    assert!(test("[[ab]c]", "v", "c")?);
    assert!(!test("[^[^a]]", "v", "b")?);
    assert!(test("[^[^a]]", "v", "a")?);
    assert!(test("[[^a]]", "v", "b")?);
    assert!(!test("[[^a]]", "v", "a")?);
    assert!(valid("[[]]", "v"));
    assert!(valid("[[a][b]]", "v"));
    Ok(())
}

// ===== reserved punctuators and syntax characters =====

#[test]
fn v_reserved_punctuators() -> Result<(), RegexError> {
    // Singles are fine unescaped; doubled occurrences are syntax errors.
    for doubled in [
        "!!", "##", "$$", "%%", "**", "++", ",,", "..", "::", ";;", "<<", "==", ">>", "??", "@@",
        "``", "~~",
    ] {
        assert!(
            !valid(&format!("[{doubled}]"), "v"),
            "[{doubled}] must fail"
        );
    }
    assert!(valid("[&]", "v"));
    assert!(valid("[!]", "v"));
    assert!(valid("[#]", "v"));
    assert!(valid("[~]", "v"));
    assert!(valid(r"[\&\!\#\%\,\:\;\<\=\>\@\`\~]", "v"));
    assert!(test("[&]", "v", "&")?);
    assert!(test(r"[\&]", "v", "&")?);
    // `[^^]` is the negated class of `^` (valid); `[^^^]` has a doubled `^^`.
    assert!(valid("[^^]", "v"));
    assert!(test("[^^]", "v", "a")?);
    assert!(!test("[^^]", "v", "^")?);
    assert!(!valid("[^^^]", "v"));
    Ok(())
}

// ===== \q string literals =====

#[test]
fn v_string_literals() -> Result<(), RegexError> {
    assert!(valid(r"[\q{}]", "v"));
    assert!(valid(r"[\q{abc|d}]", "v"));
    assert!(valid(r"[\q{a|}]", "v"));
    assert_eq!(matched(r"[\q{ab|a}]", "v", "ab")?, Some("ab".to_owned()));
    assert_eq!(matched(r"[\q{ab|a}]b", "v", "ab")?, Some("ab".to_owned()));
    assert_eq!(matched(r"[\q{ab}x]", "v", "ab")?, Some("ab".to_owned()));
    assert_eq!(
        matched(r"[\q{ab}]+", "v", "ababab")?,
        Some("ababab".to_owned())
    );
    assert_eq!(matched(r"x[\q{}]y", "v", "xy")?, Some("xy".to_owned()));
    assert_eq!(matched(r"[\q{}]+", "v", "aa")?, Some(String::new()));
    // Escaped syntax characters inside strings.
    assert_eq!(matched(r"[\q{a\-b}]", "v", "a-b")?, Some("a-b".to_owned()));
    assert_eq!(matched(r"[\q{a\|b}]", "v", "a|b")?, Some("a|b".to_owned()));
    assert_eq!(matched(r"[\q{\[\]}]", "v", "[]")?, Some("[]".to_owned()));
    // Hyphen, slash, parentheses and brackets are invalid unescaped in strings.
    for bad in [
        r"[\q{a-b}]",
        r"[\q{a/b}]",
        r"[\q{(}]",
        r"[\q{[}]",
        r"[\q{!!}]",
        r"[\q{a&&b}]",
        r"[\q{\d}]",
    ] {
        assert!(!valid(bad, "v"), "expected error: {bad}");
    }
    // `\q` outside a class is not an escape at all.
    assert!(!valid(r"\q{ab}", "v"));
    assert!(!valid(r"\q", "v"));
    Ok(())
}

#[test]
fn v_string_priority_across_backtracking() -> Result<(), RegexError> {
    // The longest string is tried first; backtracking still finds shorter ones.
    assert_eq!(
        matched(r"(?:[\q{ab|a}]b)", "v", "ab")?,
        Some("ab".to_owned())
    );
    assert_eq!(
        matched(r"[\q{ab|abc}]", "v", "abc")?,
        Some("abc".to_owned())
    );
    assert_eq!(
        matched(r"(?:[\q{ab}x]){2}", "v", "abx")?,
        Some("abx".to_owned())
    );
    Ok(())
}

#[test]
fn v_strings_in_lookaround() -> Result<(), RegexError> {
    assert_eq!(
        matched(r"(?<=[\q{ab}])c", "v", "abc")?,
        Some("c".to_owned())
    );
    assert_eq!(matched(r"c(?=[\q{ab}])", "v", "cab")?, Some("c".to_owned()));
    assert!(test(r"(?<![\q{ab}])c", "v", "xc")?);
    assert!(!test(r"(?<![\q{ab}])c", "v", "abc")?);
    Ok(())
}

// ===== negated string classes are early errors =====

#[test]
fn v_negated_string_errors() {
    assert!(!valid(r"[^\q{ab}]", "v"));
    assert!(!valid(r"[^\p{Basic_Emoji}]", "v"));
    assert!(!valid(r"[^[\q{ab}--\q{ab}]]", "v"));
    // Intersection with a single-character operand may not contain strings.
    assert!(valid(r"[^\p{Basic_Emoji}&&\q{a}]", "v"));
    assert!(!valid(r"[^\p{Basic_Emoji}&&\q{ab}]", "v"));
    // \P may never name a property of strings.
    assert!(!valid(r"\P{Basic_Emoji}", "v"));
    assert!(!valid(r"[\P{RGI_Emoji}]", "v"));
}

// ===== case folding in vi mode =====

#[test]
fn vi_case_folding() -> Result<(), RegexError> {
    assert!(test("[k]", "vi", "\u{212A}")?); // KELVIN SIGN
    assert!(!test("[^k]", "vi", "\u{212A}")?);
    assert!(test(r"[\w]", "vi", "\u{212A}")?);
    assert!(!test(r"[\W]", "vi", "\u{212A}")?);
    assert!(test("[a-z]", "vi", "A")?);
    assert!(test(r"[\q{ab}]", "vi", "AB")?);
    assert!(test(r"[\q{AB}]", "vi", "ab")?);
    // Spec-correct: length-one strings are characters and fold (V8 bug 571793422).
    assert!(test(r"[\q{a}]", "vi", "A")?);
    assert!(test(r"[\q{A}]", "vi", "a")?);
    assert!(test(r"[\q{k}]", "vi", "\u{212A}")?);
    // Sigma folding.
    assert!(test("[σ]", "vi", "Σ")?);
    assert!(test("[ς]", "vi", "σ")?);
    // Range folding includes both cases through input canonicalization.
    assert!(test("[ā-č]", "vi", "Ă")?);
    assert!(test("[ā-č]", "vi", "ă")?);
    // Folding applies before set operations.
    assert!(test("[[A]&&[a]]", "vi", "a")?);
    assert!(!test("[[A]--[a]]", "vi", "a")?);
    assert!(!test("[[A]--[a]]", "vi", "A")?);
    Ok(())
}

// ===== Unicode property escapes =====

#[test]
fn property_escapes_binary() -> Result<(), RegexError> {
    assert!(test(r"\p{ASCII}", "v", "a")?);
    assert!(!test(r"\p{ASCII}", "v", "ü")?);
    assert!(test(r"\p{ASCII}", "u", "a")?);
    assert!(test(r"\p{Any}", "v", "😀")?);
    assert!(test(r"\p{White_Space}", "v", " ")?);
    assert!(test(r"\p{space}", "v", "\u{2028}")?);
    assert!(test(r"\p{AHex}", "v", "F")?);
    assert!(!test(r"\p{AHex}", "v", "G")?);
    assert!(test(r"\p{Alphabetic}", "v", "α")?);
    assert!(test(r"\p{Assigned}", "v", "a")?);
    assert!(!test(r"\p{Assigned}", "v", "\u{FFFF}")?);
    assert!(test(r"\p{Uppercase}", "vi", "A")?);
    assert!(test(r"\p{ID_Start}", "v", "π")?);
    assert!(!valid(r"\p{Foo}", "v"));
    assert!(!valid(r"\p{ascii}", "v")); // strict spelling
    Ok(())
}

#[test]
fn property_escapes_enumerated() -> Result<(), RegexError> {
    assert!(test(r"\p{General_Category=Letter}", "v", "x")?);
    assert!(!test(r"\p{General_Category=Letter}", "v", "5")?);
    assert!(test(r"\p{gc=Lu}", "v", "A")?);
    assert!(!test(r"\p{gc=Lu}", "v", "a")?);
    assert!(test(r"\p{L}", "v", "x")?);
    assert!(test(r"\p{L}", "v", "æ")?);
    assert!(test(r"\p{Script=Greek}", "v", "α")?);
    assert!(test(r"\p{sc=Grek}", "v", "α")?);
    assert!(test(r"\p{Script_Extensions=Greek}", "v", "α")?);
    assert!(!valid(r"\p{general_category=Letter}", "v"));
    assert!(!valid(r"\p{gc=NotAValue}", "v"));
    assert!(!valid(r"\p{Script=NotAScript}", "v"));
    // Binary properties cannot use the = form.
    assert!(!valid(r"\p{ASCII=true}", "v"));
    // \P negation
    assert!(test(r"\P{Letter}", "v", "5")?);
    assert!(!test(r"\P{Letter}", "v", "x")?);
    Ok(())
}

#[test]
fn properties_of_strings() -> Result<(), RegexError> {
    // RGI emoji sequences match as a unit, longest first.
    assert_eq!(matched(r"\p{RGI_Emoji}", "v", "👨‍👩‍👧‍👦")?, Some("👨‍👩‍👧‍👦".to_owned()));
    assert_eq!(matched(r"\p{RGI_Emoji}", "v", "👍🏽")?, Some("👍🏽".to_owned()));
    assert_eq!(
        matched(r"\p{RGI_Emoji_Flag_Sequence}", "v", "🇺🇸")?,
        Some("🇺🇸".to_owned())
    );
    assert_eq!(
        matched(r"\p{Emoji_Keycap_Sequence}", "v", "3\u{FE0F}\u{20E3}")?,
        Some("3\u{FE0F}\u{20E3}".to_owned())
    );
    // Basic_Emoji: bare © is not a basic emoji; the VS16 sequence is.
    assert!(!test(r"^\p{Basic_Emoji}$", "v", "©")?);
    assert_eq!(
        matched(r"\p{Basic_Emoji}", "v", "©\u{FE0F}")?,
        Some("©\u{FE0F}".to_owned())
    );
    assert!(test(r"\p{Basic_Emoji}", "v", "😀")?);
    // Properties of strings require the v flag.
    assert!(!valid(r"\p{RGI_Emoji}", "u"));
    assert!(valid(r"\p{RGI_Emoji}", "v"));
    // ZWJ sequence: the whole sequence matches as one unit.
    assert_eq!(
        matched(r"^\p{RGI_Emoji}$", "v", "👨‍👩‍👧‍👦")?,
        Some("👨‍👩‍👧‍👦".to_owned())
    );
    Ok(())
}

#[test]
fn property_escapes_in_class_operations() -> Result<(), RegexError> {
    assert!(test(r"[\p{ASCII}&&\p{Lowercase}]", "v", "a")?);
    assert!(!test(r"[\p{ASCII}&&\p{Lowercase}]", "v", "A")?);
    assert!(test(r"[\p{L}--\p{Lu}]", "v", "a")?);
    assert!(!test(r"[\p{L}--\p{Lu}]", "v", "A")?);
    assert!(test(r"[\d&&\q{0|2|4}]", "v", "4")?);
    assert!(!test(r"[\d&&\q{0|2|4}]", "v", "3")?);
    Ok(())
}

// ===== engine parity: backtracker vs NFA =====

#[test]
fn v_strings_with_backreferences_use_backtracker() -> Result<(), RegexError> {
    // A backreference forces the backtracking engine; string alternation must
    // behave identically there.
    assert_eq!(
        matched(r"(x)[\q{ab}a]\1", "v", "xabx")?,
        Some("xabx".to_owned())
    );
    assert!(test(r"(a)\1[\q{bc}]", "v", "aabc")?);
    assert!(!test(r"(a)\1[\q{bc}]", "v", "aab")?);
    Ok(())
}

#[test]
fn v_quantifiers_and_anchors_over_sets() -> Result<(), RegexError> {
    assert!(test(r"^[\q{ab}x]+$", "v", "abxab")?);
    assert!(!test(r"^[\q{ab}x]+$", "v", "abz")?);
    assert!(test(r"^[\p{RGI_Emoji}]+$", "v", "😀👍🏽")?);
    assert_eq!(matched(r"[\q{}]*a", "v", "a")?, Some("a".to_owned()));
    Ok(())
}

// ===== contrast with u mode =====

#[test]
fn u_mode_contrast() -> Result<(), RegexError> {
    // In u mode there are no class sets: && is two literal ampersands.
    assert!(test("[a&&b]", "u", "&")?);
    // \p works in u mode for code-point properties.
    assert!(test(r"\p{Lu}", "u", "A")?);
    // There are no nested classes in u mode; the trailing lone bracket is an error.
    assert!(!valid("[[a]]", "u"));
    Ok(())
}

#[test]
fn property_escapes_inside_u_mode_classes() -> Result<(), RegexError> {
    // `ClassEscape :: CharacterClassEscape` applies in u-mode classes too.
    assert!(test(r"[\p{Lu}]", "u", "A")?);
    assert!(!test(r"[\p{Lu}]", "u", "a")?);
    assert!(test(r"[\p{Lu}]", "ui", "a")?);
    assert!(test(r"[\P{Lu}]", "u", "a")?);
    assert!(!test(r"[\P{Lu}]", "u", "A")?);
    assert!(test(r"[\p{sc=Greek}]", "u", "α")?);
    assert!(test(r"[a\p{Hex_Digit}]", "u", "5")?);
    assert!(test(r"[\p{Lu}x]", "u", "x")?);
    // Same through v-mode classes.
    assert!(test(r"[\p{Lu}]", "v", "A")?);
    assert!(test(r"[\p{Lu}x]", "v", "x")?);
    assert!(test(r"[\P{Lu}]", "v", "a")?);
    // Properties of strings are invalid in u even inside classes.
    assert!(!valid(r"[\p{RGI_Emoji}]", "u"));
    Ok(())
}
