//! Guarding tests for the heavy character-class and backtracking workloads
//! that dominate Test262's generated `RegExp` files. Timings are deliberately
//! generous bounds that catch a return to per-position allocation or a
//! non-linear backtracking path without turning into a hardware benchmark.

use std::time::{Duration, Instant};

use ae_regex::{EngineKind, RegExp, RegexError};

fn non_space_bmp_units() -> Vec<u16> {
    let mut units = Vec::new();
    for unit in 0..=u16::MAX {
        let cp = u32::from(unit);
        let space = matches!(
            cp,
            0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
                ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
        );
        if !space {
            units.push(unit);
        }
    }
    units
}

#[test]
fn character_class_escape_scan_is_linear() -> Result<(), RegexError> {
    let re = RegExp::compile(r"\s", "")?;
    assert_eq!(re.engine_kind(), EngineKind::Linear);
    let base = non_space_bmp_units();
    let mut input = Vec::with_capacity(base.len() * 16);
    for _ in 0..16 {
        input.extend_from_slice(&base);
    }
    let started = Instant::now();
    let found = re.exec_units(&input, 0, false)?;
    let elapsed = started.elapsed();
    assert!(found.is_none());
    assert!(
        elapsed < Duration::from_secs(3),
        "linear character-class scan took {elapsed:?}"
    );
    Ok(())
}

#[test]
fn unicode_property_class_anchored_scan_is_fast() -> Result<(), RegexError> {
    let re = RegExp::compile(r"^\p{Alphabetic}+$", "u")?;
    assert_eq!(re.engine_kind(), EngineKind::Linear);
    let input: Vec<u16> = "a".repeat(1_000_000).encode_utf16().collect();
    let started = Instant::now();
    let found = re.exec_units(&input, 0, false)?.ok_or_else(|| RegexError {
        message: "anchored property class must match".to_owned(),
        offset: None,
    })?;
    let elapsed = started.elapsed();
    assert_eq!((found.start, found.end), (0, input.len()));
    assert!(
        elapsed < Duration::from_secs(3),
        "anchored property-class scan took {elapsed:?}"
    );
    Ok(())
}

#[test]
fn nested_quantifiers_and_unicode_search_remain_bounded() -> Result<(), RegexError> {
    let linear = RegExp::compile(r"^(?:a|aa)+$", "")?;
    assert_eq!(linear.engine_kind(), EngineKind::Linear);
    let text = format!("{}b", "a".repeat(512));
    let started = Instant::now();
    assert!(linear.exec(&text, 0)?.is_none());
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "ambiguous alternation backtracked for {elapsed:?}"
    );

    let unicode = RegExp::compile(r"^\p{Alphabetic}+$", "u")?;
    let astral = format!("a{}", "😀".repeat(8));
    assert!(unicode.exec(&astral, 0)?.is_none());
    Ok(())
}

#[test]
fn linear_class_matching_handles_unsorted_and_modifier_classes() -> Result<(), RegexError> {
    let unsorted = RegExp::compile(r"^[za]+$", "")?;
    assert!(unsorted.test("zaz")?);
    assert!(!unsorted.test("b")?);
    let folded = RegExp::compile(r"^(?i:[a-c])$", "")?;
    assert!(folded.test("B")?);
    assert!(!folded.test("d")?);
    let literal = RegExp::compile(r"(?m:^a$)", "")?;
    assert!(literal.test("\na")?);
    let dot_all = RegExp::compile(r"^(?s:.)+$", "")?;
    assert!(dot_all.test("a\nb")?);
    let complement = RegExp::compile(r"^[\D]+$", "")?;
    assert!(complement.test("ab")?);
    assert!(!complement.test("5")?);
    Ok(())
}

#[test]
fn compiled_backtracker_restores_captures_across_branches() -> Result<(), RegexError> {
    let branch = RegExp::compile(r"^(a|ab)\1$", "")?;
    assert_eq!(branch.engine_kind(), EngineKind::Backtrack);
    let found = branch.exec("abab", 0)?.ok_or_else(|| RegexError {
        message: "expected (a|ab)\\1 to match abab after backtracking".to_owned(),
        offset: None,
    })?;
    assert_eq!(found.group_spans, vec![Some((0, 4)), Some((0, 2))]);
    assert_eq!(
        branch.exec("aa", 0)?.map(|m| m.group_spans),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );
    assert!(branch.exec("aba", 0)?.is_none());

    let repeated = RegExp::compile(r"^(a+)\1$", "")?;
    let started = Instant::now();
    let found = repeated
        .exec(&"a".repeat(2_000), 0)?
        .ok_or_else(|| RegexError {
            message: "expected anchored backreference to match".to_owned(),
            offset: None,
        })?;
    let elapsed = started.elapsed();
    assert_eq!(found.group_spans.first(), Some(&Some((0, 2_000))));
    assert_eq!(found.group_spans.get(1), Some(&Some((0, 1_000))));
    assert!(
        elapsed < Duration::from_secs(3),
        "backtracker journal match took {elapsed:?}"
    );
    Ok(())
}
