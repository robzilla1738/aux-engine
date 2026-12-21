//! `XSLT` 1.0 number formatting.
//!
//! Spec: XSLT 1.0 §7.7 (`xsl:number`) and §12.3 (`format-number`, `xsl:decimal-format`).
//! `format-number` follows the JDK 1.1 `DecimalFormat` pattern syntax named by that section.
//! There is no locale or ICU data in this crate. `zero-digit` still selects a contiguous
//! Unicode digit run, and `xsl:number` `lang` does not select another alphabet: alphabetic
//! sequences are the Latin letters implied by the format token, and roman numerals are the
//! standard subtractive sequence. `xsl:sort` `lang` is handled beside sorting, with the same
//! limitation.

use std::collections::BTreeMap;

use crate::XsltError;

/// Symbols for one `xsl:decimal-format`. Spec: XSLT 1.0 §12.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecimalFormat {
    pub decimal_separator: char,
    pub grouping_separator: char,
    pub infinity: String,
    pub minus_sign: char,
    pub nan: String,
    pub percent: char,
    pub per_mille: char,
    pub zero_digit: char,
    pub digit: char,
    pub pattern_separator: char,
}

impl Default for DecimalFormat {
    fn default() -> Self {
        Self {
            decimal_separator: '.',
            grouping_separator: ',',
            infinity: "Infinity".to_owned(),
            minus_sign: '-',
            nan: "NaN".to_owned(),
            percent: '%',
            per_mille: '\u{2030}',
            zero_digit: '0',
            digit: '#',
            pattern_separator: ';',
        }
    }
}

impl DecimalFormat {
    /// Rejects a decimal format whose special characters are not distinct.
    ///
    /// # Errors
    /// Returns an error when two roles share one character.
    pub(crate) fn validate(&self) -> Result<(), XsltError> {
        let roles = [
            self.decimal_separator,
            self.grouping_separator,
            self.minus_sign,
            self.percent,
            self.per_mille,
            self.zero_digit,
            self.digit,
            self.pattern_separator,
        ];
        for (index, role) in roles.iter().enumerate() {
            if roles[index + 1..].contains(role) {
                return Err(XsltError::new(
                    "xsl:decimal-format uses one character for two roles",
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn empty_decimal_formats() -> &'static BTreeMap<String, DecimalFormat> {
    use std::sync::OnceLock;
    static EMPTY: OnceLock<BTreeMap<String, DecimalFormat>> = OnceLock::new();
    EMPTY.get_or_init(BTreeMap::new)
}

pub(crate) fn default_decimal_format() -> &'static DecimalFormat {
    use std::sync::OnceLock;
    static FORMAT: OnceLock<DecimalFormat> = OnceLock::new();
    FORMAT.get_or_init(DecimalFormat::default)
}

/// Applies one `xsl:decimal-format` character or string attribute.
///
/// # Errors
/// Returns an error when a character-valued attribute is not a single character.
pub(crate) fn apply_decimal_format_attribute(
    format: &mut DecimalFormat,
    name: &str,
    value: &str,
) -> Result<(), XsltError> {
    let one = || -> Result<char, XsltError> {
        let mut chars = value.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) => Ok(ch),
            _ => Err(XsltError::new(
                "xsl:decimal-format character attribute must be one character",
            )),
        }
    };
    match name {
        "decimal-separator" => format.decimal_separator = one()?,
        "grouping-separator" => format.grouping_separator = one()?,
        "infinity" => value.clone_into(&mut format.infinity),
        "minus-sign" => format.minus_sign = one()?,
        "NaN" => value.clone_into(&mut format.nan),
        "percent" => format.percent = one()?,
        "per-mille" => format.per_mille = one()?,
        "zero-digit" => format.zero_digit = one()?,
        "digit" => format.digit = one()?,
        "pattern-separator" => format.pattern_separator = one()?,
        _ => {
            return Err(XsltError::new(format!(
                "unknown xsl:decimal-format attribute {name}"
            )));
        }
    }
    Ok(())
}

/// Formats `value` with a JDK 1.1 decimal pattern. Spec: XSLT 1.0 §12.3.
///
/// # Errors
/// Returns an error for a malformed pattern, including a currency sign.
pub(crate) fn format_number(
    value: f64,
    pattern: &str,
    format: &DecimalFormat,
) -> Result<String, XsltError> {
    // Spec: XSLT 1.0 §12.3. The pattern must not contain the currency sign, quoted or not.
    if pattern.contains('\u{00A4}') {
        return Err(XsltError::new(
            "format-number pattern must not contain the currency sign",
        ));
    }
    let (positive, negative) = parse_pattern(pattern, format)?;
    if value.is_nan() {
        return Ok(format.nan.clone());
    }
    // Spec: XSLT 1.0 §12.3 and JDK 1.1 DecimalFormat. An explicit negative subpattern
    // supplies only the negative prefix and suffix; its digits, minimum digits, grouping,
    // and multiplier are ignored in favour of the positive subpattern's.
    let explicit_negative = value.is_sign_negative() && negative.is_some();
    let affix = if explicit_negative {
        negative.as_ref().unwrap_or(&positive)
    } else {
        &positive
    };
    if value.is_infinite() {
        let mut out = affix.prefix.clone();
        if value.is_sign_negative() && !explicit_negative {
            out.push(format.minus_sign);
        }
        out.push_str(&format.infinity);
        out.push_str(&affix.suffix);
        return Ok(out);
    }
    let magnitude = value.abs() * positive.multiplier;
    let (int_digits, frac_digits) = round_digits(magnitude, positive.max_frac)?;
    let mut int_text = render_integer(
        &int_digits,
        positive.min_int,
        positive.group,
        format.grouping_separator,
    );
    let frac_text = render_fraction(&frac_digits, positive.min_frac);
    if int_text.is_empty() && frac_text.is_empty() {
        int_text.push('0');
    }
    let mut out = String::new();
    if value.is_sign_negative() && !explicit_negative {
        out.push(format.minus_sign);
    }
    out.push_str(&affix.prefix);
    out.push_str(&map_digits(&int_text, format.zero_digit));
    if !frac_text.is_empty() {
        out.push(format.decimal_separator);
        out.push_str(&map_digits(&frac_text, format.zero_digit));
    }
    out.push_str(&affix.suffix);
    Ok(out)
}

struct Subpattern {
    prefix: String,
    suffix: String,
    min_int: usize,
    min_frac: usize,
    max_frac: usize,
    group: usize,
    multiplier: f64,
}

enum PatternToken {
    Lit(char),
    Digit,
    Zero,
    Decimal,
    Group,
    Percent,
    PerMille,
    Separator,
}

fn parse_pattern(
    pattern: &str,
    format: &DecimalFormat,
) -> Result<(Subpattern, Option<Subpattern>), XsltError> {
    let tokens = scan_pattern(pattern, format)?;
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for token in tokens {
        if matches!(token, PatternToken::Separator) {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(token);
        }
    }
    parts.push(current);
    if parts.len() > 2 {
        return Err(XsltError::new(
            "format-number pattern has more than two subpatterns",
        ));
    }
    let positive = subpattern(&parts[0], format)?;
    let negative = match parts.get(1) {
        Some(tokens) => Some(subpattern(tokens, format)?),
        None => None,
    };
    Ok((positive, negative))
}

fn scan_pattern(pattern: &str, format: &DecimalFormat) -> Result<Vec<PatternToken>, XsltError> {
    let mut tokens = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            let Some(next) = chars.next() else {
                return Err(XsltError::new(
                    "unterminated quote in format-number pattern",
                ));
            };
            if next == '\'' {
                tokens.push(PatternToken::Lit('\''));
                continue;
            }
            tokens.push(PatternToken::Lit(next));
            loop {
                match chars.next() {
                    Some('\'') if chars.peek() == Some(&'\'') => {
                        chars.next();
                        tokens.push(PatternToken::Lit('\''));
                    }
                    Some('\'') => break,
                    Some(quoted) => tokens.push(PatternToken::Lit(quoted)),
                    None => {
                        return Err(XsltError::new(
                            "unterminated quote in format-number pattern",
                        ));
                    }
                }
            }
            continue;
        }
        tokens.push(literal_or_special(ch, format)?);
    }
    Ok(tokens)
}

fn literal_or_special(ch: char, format: &DecimalFormat) -> Result<PatternToken, XsltError> {
    if ch == '\u{00A4}' {
        return Err(XsltError::new(
            "format-number pattern must not contain the currency sign",
        ));
    }
    Ok(if ch == format.digit {
        PatternToken::Digit
    } else if ch == format.zero_digit {
        PatternToken::Zero
    } else if ch == format.decimal_separator {
        PatternToken::Decimal
    } else if ch == format.grouping_separator {
        PatternToken::Group
    } else if ch == format.pattern_separator {
        PatternToken::Separator
    } else if ch == format.percent {
        PatternToken::Percent
    } else if ch == format.per_mille {
        PatternToken::PerMille
    } else {
        PatternToken::Lit(ch)
    })
}

fn subpattern(tokens: &[PatternToken], format: &DecimalFormat) -> Result<Subpattern, XsltError> {
    let is_number = |token: &PatternToken| {
        matches!(
            token,
            PatternToken::Digit | PatternToken::Zero | PatternToken::Decimal | PatternToken::Group
        )
    };
    let Some(start) = tokens.iter().position(is_number) else {
        return Err(XsltError::new("format-number pattern has no digit"));
    };
    let end = tokens.iter().rposition(is_number).unwrap_or(start);
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut multiplier = 1.0_f64;
    let mut saw_percent = false;
    let mut saw_permille = false;
    for token in tokens.iter().take(start) {
        push_affix(
            token,
            &mut prefix,
            &mut saw_percent,
            &mut saw_permille,
            format,
        )?;
    }
    for token in tokens.iter().skip(end + 1) {
        push_affix(
            token,
            &mut suffix,
            &mut saw_percent,
            &mut saw_permille,
            format,
        )?;
    }
    if saw_percent {
        multiplier = 100.0;
    }
    if saw_permille {
        multiplier = 1000.0;
    }
    if saw_percent && saw_permille {
        return Err(XsltError::new(
            "format-number pattern uses both percent and per-mille",
        ));
    }
    let number = &tokens[start..=end];
    let mut min_int = 0_usize;
    let mut min_frac = 0_usize;
    let mut max_frac = 0_usize;
    let mut group = 0_usize;
    let mut since_group = 0_usize;
    let mut seen_group = false;
    let mut in_fraction = false;
    let mut zero_in_integer = false;
    let mut digit_in_fraction = false;
    for token in number {
        match token {
            PatternToken::Decimal if in_fraction => {
                return Err(XsltError::new(
                    "format-number pattern has two decimal separators",
                ));
            }
            PatternToken::Decimal => in_fraction = true,
            PatternToken::Group if in_fraction => {
                return Err(XsltError::new(
                    "format-number grouping separator is inside the fraction",
                ));
            }
            PatternToken::Group => {
                seen_group = true;
                since_group = 0;
            }
            PatternToken::Zero if in_fraction && digit_in_fraction => {
                return Err(XsltError::new(
                    "format-number fraction has a zero digit after an optional digit",
                ));
            }
            PatternToken::Zero if in_fraction => {
                min_frac += 1;
                max_frac += 1;
            }
            PatternToken::Digit if in_fraction => {
                digit_in_fraction = true;
                max_frac += 1;
            }
            PatternToken::Digit if zero_in_integer => {
                return Err(XsltError::new(
                    "format-number integer has an optional digit after a zero",
                ));
            }
            PatternToken::Digit => {
                since_group += 1;
            }
            PatternToken::Zero => {
                zero_in_integer = true;
                min_int += 1;
                since_group += 1;
            }
            PatternToken::Lit(_)
            | PatternToken::Percent
            | PatternToken::PerMille
            | PatternToken::Separator => {
                return Err(XsltError::new(
                    "format-number pattern mixes literals into the number",
                ));
            }
        }
    }
    if seen_group {
        group = since_group;
        if group == 0 {
            return Err(XsltError::new(
                "format-number grouping separator is not followed by a digit",
            ));
        }
    }
    Ok(Subpattern {
        prefix,
        suffix,
        min_int,
        min_frac,
        max_frac,
        group,
        multiplier,
    })
}

fn push_affix(
    token: &PatternToken,
    out: &mut String,
    saw_percent: &mut bool,
    saw_permille: &mut bool,
    format: &DecimalFormat,
) -> Result<(), XsltError> {
    match token {
        PatternToken::Lit(ch) => out.push(*ch),
        PatternToken::Percent => {
            *saw_percent = true;
            out.push(format.percent);
        }
        PatternToken::PerMille => {
            *saw_permille = true;
            out.push(format.per_mille);
        }
        PatternToken::Digit
        | PatternToken::Zero
        | PatternToken::Decimal
        | PatternToken::Group
        | PatternToken::Separator => {
            return Err(XsltError::new("format-number pattern is malformed"));
        }
    }
    Ok(())
}

#[allow(clippy::float_cmp)]
fn round_digits(value: f64, max_frac: usize) -> Result<(String, String), XsltError> {
    let scale = 10_f64.powi(i32::try_from(max_frac).unwrap_or(i32::MAX));
    let scaled = value * scale;
    if !scaled.is_finite() {
        return Err(XsltError::new("format-number value is out of range"));
    }
    // JDK 1.1 half-away-from-zero on the scaled magnitude. `f64::round` matches that for finite values.
    let rounded = scaled.round();
    if !rounded.is_finite() {
        return Err(XsltError::new("format-number value is out of range"));
    }
    let mut digits = format!("{rounded:.0}");
    if digits == "-0" || digits.starts_with('-') {
        digits = digits.trim_start_matches('-').to_owned();
    }
    while digits.len() <= max_frac {
        digits.insert(0, '0');
    }
    let split = digits.len() - max_frac;
    Ok((digits[..split].to_owned(), digits[split..].to_owned()))
}

fn render_integer(int_digits: &str, min_int: usize, group: usize, separator: char) -> String {
    let mut digits = int_digits.trim_start_matches('0').to_owned();
    if digits.is_empty() {
        digits.push('0');
    }
    while digits.len() < min_int {
        digits.insert(0, '0');
    }
    if min_int == 0 && digits == "0" {
        digits.clear();
    }
    if group == 0 || digits.is_empty() {
        return digits;
    }
    let mut grouped = String::new();
    for (index, ch) in digits.chars().rev().enumerate() {
        if index > 0 && index.is_multiple_of(group) {
            grouped.push(separator);
        }
        grouped.push(ch);
    }
    grouped.chars().rev().collect()
}

fn render_fraction(frac_digits: &str, min_frac: usize) -> String {
    let mut end = frac_digits.len();
    while end > min_frac && frac_digits.as_bytes().get(end - 1) == Some(&b'0') {
        end -= 1;
    }
    frac_digits[..end].to_owned()
}

fn map_digits(digits: &str, zero_digit: char) -> String {
    let base = u32::from(zero_digit);
    let ascii_zero = u32::from('0');
    digits
        .chars()
        .map(|ch| match ch {
            '0'..='9' => char::from_u32(base + (u32::from(ch) - ascii_zero)).unwrap_or(ch),
            other => other,
        })
        .collect()
}

/// One `xsl:number` format token. Spec: XSLT 1.0 §7.7.1.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NumberToken {
    Decimal { width: usize, zero: char },
    Letters { upper: bool },
    Roman { upper: bool },
}

struct XslNumberFormat {
    prefix: String,
    suffix: String,
    tokens: Vec<NumberToken>,
    separators: Vec<String>,
}

/// Formats the positive integers produced by `xsl:number`.
///
/// `lang` is accepted and does not select a collation or a non-Latin alphabet.
/// There is no per-language alphabet table in this crate. `letter-value="alphabetic"`
/// on an `i` or `I` token asks for an alphabetic sequence that starts at that letter
/// (XSLT 1.0 §7.7.1). That sequence is not implemented, so the token falls back to `1`,
/// which is the required recovery for an unsupported numbering sequence. The default
/// and `letter-value="traditional"` keep roman numerals for `i` and `I`.
pub(crate) fn format_xsl_numbers(
    numbers: &[usize],
    format: &str,
    letter_value: Option<&str>,
    _lang: Option<&str>,
    grouping: Option<(char, usize)>,
) -> Result<String, XsltError> {
    if numbers.is_empty() {
        return Ok(String::new());
    }
    let parsed = parse_xsl_format(format, letter_value)?;
    let mut out = parsed.prefix;
    for (index, number) in numbers.iter().copied().enumerate() {
        if index > 0 {
            // Spec: XSLT 1.0 §7.7.1. The separator is the one preceding the format token
            // used for this number. Extra numbers reuse the last separator, or ".".
            let separator = parsed
                .separators
                .get(index - 1)
                .or(parsed.separators.last())
                .map_or(".", String::as_str);
            out.push_str(separator);
        }
        let token = parsed
            .tokens
            .get(index)
            .or(parsed.tokens.last())
            .ok_or_else(|| XsltError::new("xsl:number format has no token"))?;
        out.push_str(&render_xsl_token(number, token, grouping)?);
    }
    out.push_str(&parsed.suffix);
    Ok(out)
}

fn parse_xsl_format(
    format: &str,
    letter_value: Option<&str>,
) -> Result<XslNumberFormat, XsltError> {
    let alphabetic = letter_value == Some("alphabetic");
    let mut runs: Vec<(bool, String)> = Vec::new();
    for ch in format.chars() {
        let is_token = is_number_format_char(ch);
        if runs.last().is_some_and(|(token, _)| *token == is_token) {
            if let Some((_, text)) = runs.last_mut() {
                text.push(ch);
            }
        } else {
            runs.push((is_token, ch.to_string()));
        }
    }
    let mut prefix = String::new();
    let mut tokens = Vec::new();
    let mut separators = Vec::new();
    let mut suffix = String::new();
    let mut index = 0_usize;
    if runs.first().is_some_and(|(is_token, _)| !is_token) {
        prefix.clone_from(&runs[0].1);
        index = 1;
    }
    while index < runs.len() {
        if runs[index].0 {
            tokens.push(number_token(&runs[index].1, alphabetic)?);
            index += 1;
            if index < runs.len() && !runs[index].0 {
                let between = index + 1 < runs.len() && runs[index + 1].0;
                if between {
                    separators.push(runs[index].1.clone());
                } else {
                    suffix.clone_from(&runs[index].1);
                }
                index += 1;
            }
        } else {
            suffix.push_str(&runs[index].1);
            index += 1;
        }
    }
    if tokens.is_empty() {
        tokens.push(NumberToken::Decimal {
            width: 1,
            zero: '0',
        });
    }
    Ok(XslNumberFormat {
        prefix,
        suffix,
        tokens,
        separators,
    })
}

fn is_number_format_char(ch: char) -> bool {
    // Spec: XSLT 1.0 §7.7.1. Alphanumeric is Unicode Nd/Nl/No/Lu/Ll/Lt/Lm/Lo.
    ch.is_alphanumeric()
}

fn number_token(token: &str, alphabetic: bool) -> Result<NumberToken, XsltError> {
    if token.is_empty() {
        return Err(XsltError::new("empty xsl:number format token"));
    }
    // `i`/`I` are roman unless `letter-value="alphabetic"` selects an unsupported
    // alphabetic sequence, which §7.7.1 says to format with `1` (the final fallback).
    if !alphabetic && token == "i" {
        return Ok(NumberToken::Roman { upper: false });
    }
    if !alphabetic && token == "I" {
        return Ok(NumberToken::Roman { upper: true });
    }
    if token == "a" {
        return Ok(NumberToken::Letters { upper: false });
    }
    if token == "A" {
        return Ok(NumberToken::Letters { upper: true });
    }
    if let Some(zero) = decimal_token(token) {
        return Ok(NumberToken::Decimal {
            width: token.chars().count(),
            zero,
        });
    }
    Ok(NumberToken::Decimal {
        width: 1,
        zero: '0',
    })
}

/// A decimal format token: its last character has Unicode decimal digit value 1 and
/// every preceding character is the immediately preceding code point (the zero digit).
///
/// Spec: XSLT 1.0 §7.7.1.
fn decimal_token(token: &str) -> Option<char> {
    let chars: Vec<char> = token.chars().collect();
    let last = *chars.last()?;
    if unicode_digit_value(last) != Some(1) {
        return None;
    }
    let zero = char::from_u32(u32::from(last).checked_sub(1)?)?;
    if chars[..chars.len() - 1].iter().all(|ch| *ch == zero) {
        Some(zero)
    } else {
        None
    }
}

/// Unicode `Nd` digit value, covering every contiguous decimal digit block.
///
/// Spec: Unicode Character Database `Nd` property; XSLT 1.0 §7.7.1.
fn unicode_digit_value(ch: char) -> Option<u32> {
    // Sorted (first, last) ranges. Every block starts at digit zero and has a length
    // divisible by ten, so the digit value is the offset modulo ten.
    const BLOCKS: &[(u32, u32)] = &[
        (0x0030, 0x0039),
        (0x0660, 0x0669),
        (0x06F0, 0x06F9),
        (0x07C0, 0x07C9),
        (0x0966, 0x096F),
        (0x09E6, 0x09EF),
        (0x0A66, 0x0A6F),
        (0x0AE6, 0x0AEF),
        (0x0B66, 0x0B6F),
        (0x0BE6, 0x0BEF),
        (0x0C66, 0x0C6F),
        (0x0CE6, 0x0CEF),
        (0x0D66, 0x0D6F),
        (0x0DE6, 0x0DEF),
        (0x0E50, 0x0E59),
        (0x0ED0, 0x0ED9),
        (0x0F20, 0x0F29),
        (0x1040, 0x1049),
        (0x1090, 0x1099),
        (0x17E0, 0x17E9),
        (0x1810, 0x1819),
        (0x1946, 0x194F),
        (0x19D0, 0x19D9),
        (0x1A80, 0x1A89),
        (0x1A90, 0x1A99),
        (0x1B50, 0x1B59),
        (0x1BB0, 0x1BB9),
        (0x1C40, 0x1C49),
        (0x1C50, 0x1C59),
        (0xA620, 0xA629),
        (0xA8D0, 0xA8D9),
        (0xA900, 0xA909),
        (0xA9D0, 0xA9D9),
        (0xA9F0, 0xA9F9),
        (0xAA50, 0xAA59),
        (0xABF0, 0xABF9),
        (0xFF10, 0xFF19),
        (0x104A0, 0x104A9),
        (0x10D30, 0x10D39),
        (0x11066, 0x1106F),
        (0x110F0, 0x110F9),
        (0x11136, 0x1113F),
        (0x111D0, 0x111D9),
        (0x112F0, 0x112F9),
        (0x11450, 0x11459),
        (0x114D0, 0x114D9),
        (0x11650, 0x11659),
        (0x116C0, 0x116C9),
        (0x11730, 0x11739),
        (0x118E0, 0x118E9),
        (0x11950, 0x11959),
        (0x11BF0, 0x11BF9),
        (0x11C50, 0x11C59),
        (0x11D50, 0x11D59),
        (0x11DA0, 0x11DA9),
        (0x11F50, 0x11F59),
        (0x16130, 0x16139),
        (0x16A60, 0x16A69),
        (0x16AC0, 0x16AC9),
        (0x16B50, 0x16B59),
        (0x16D70, 0x16D79),
        (0x1CCF0, 0x1CCF9),
        (0x1D7CE, 0x1D7FF),
        (0x1E140, 0x1E149),
        (0x1E2F0, 0x1E2F9),
        (0x1E4F0, 0x1E4F9),
        (0x1E5F1, 0x1E5FA),
        (0x1E950, 0x1E959),
        (0x1FBF0, 0x1FBF9),
    ];
    let code = u32::from(ch);
    let index = BLOCKS.binary_search_by(|&(first, last)| {
        if code < first {
            std::cmp::Ordering::Greater
        } else if code > last {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let (first, _) = *BLOCKS.get(index.ok()?)?;
    Some((code - first) % 10)
}

fn render_xsl_token(
    number: usize,
    token: &NumberToken,
    grouping: Option<(char, usize)>,
) -> Result<String, XsltError> {
    if number == 0 {
        return Err(XsltError::new(
            "xsl:number formatted a non-positive integer",
        ));
    }
    let text = match token {
        NumberToken::Decimal { width, zero } => {
            let mut digits = number.to_string();
            while digits.chars().count() < *width {
                digits.insert(0, '0');
            }
            if let Some((separator, size)) = grouping
                && size > 0
            {
                digits = group_digits(&digits, separator, size);
            }
            map_digits(&digits, *zero)
        }
        NumberToken::Letters { upper } => alphabetic(number, *upper),
        NumberToken::Roman { upper } => {
            let text = roman(number);
            if *upper { text.to_uppercase() } else { text }
        }
    };
    Ok(text)
}

fn group_digits(digits: &str, separator: char, size: usize) -> String {
    let mut grouped = String::new();
    for (index, ch) in digits.chars().rev().enumerate() {
        if index > 0 && index.is_multiple_of(size) {
            grouped.push(separator);
        }
        grouped.push(ch);
    }
    grouped.chars().rev().collect()
}

fn alphabetic(mut number: usize, upper: bool) -> String {
    let mut chars = Vec::new();
    while number > 0 {
        number -= 1;
        let offset = u32::try_from(number % 26).unwrap_or(0);
        chars.push(
            char::from_u32(u32::from(if upper { b'A' } else { b'a' }) + offset).unwrap_or('a'),
        );
        number /= 26;
    }
    chars.iter().rev().collect()
}

fn roman(mut number: usize) -> String {
    const TABLE: &[(usize, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, glyph) in TABLE {
        while number >= *value {
            out.push_str(glyph);
            number -= value;
        }
    }
    out
}
