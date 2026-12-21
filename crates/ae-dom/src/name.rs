//! Element, attribute, custom element, and shadow host name checks.
//!
//! Spec: WHATWG DOM §1.4 (valid element and attribute local names),
//! WHATWG DOM §4.8 (valid shadow host name), WHATWG HTML custom element name.

/// `true` when `name` is a valid element local name.
///
/// Spec: WHATWG DOM §1.4.
#[must_use]
pub(crate) fn valid_element_local_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        return chars.all(|character| !is_forbidden_element_char(character));
    }
    if first != ':' && first != '_' && u32::from(first) < 0x80 {
        return false;
    }
    chars.all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '-' | '.' | ':' | '_')
            || u32::from(character) >= 0x80
    })
}

/// `true` when `name` is a valid namespace prefix.
///
/// Spec: WHATWG DOM §1.4 — length at least 1 and no ASCII whitespace, U+0000
/// NULL, U+002F SOLIDUS, or U+003E GREATER-THAN SIGN.
#[must_use]
pub(crate) fn valid_namespace_prefix(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|character| {
            character.is_ascii_whitespace() || matches!(character, '\0' | '/' | '>')
        })
}

/// `true` when `name` is a valid attribute local name.
///
/// Spec: WHATWG DOM §1.4.
#[must_use]
pub(crate) fn valid_attribute_local_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| !is_forbidden_attribute_char(character))
}

/// `true` when `name` is a valid doctype name: no ASCII whitespace, no
/// U+0000 NULL, no U+003E (>). The empty string is valid.
///
/// Spec: WHATWG DOM §1.4, valid doctype name. Deliberately looser than the
/// XML `Name` production: `~`, `@`, `<`, `/`, and quotes are all accepted,
/// which is what `DOMImplementation-createDocumentType.html` pins.
#[must_use]
pub(crate) fn valid_doctype_name(name: &str) -> bool {
    !name
        .chars()
        .any(|character| character.is_ascii_whitespace() || matches!(character, '\0' | '>'))
}

/// `true` when `name` matches the HTML custom element production and is not reserved.
///
/// Spec: WHATWG HTML, valid custom element name.
#[must_use]
pub(crate) fn valid_custom_element_name(name: &str) -> bool {
    const RESERVED: [&str; 8] = [
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    if RESERVED.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut saw_hyphen = false;
    for character in chars {
        if character == '-' {
            saw_hyphen = true;
            continue;
        }
        if !is_pcen(character) {
            return false;
        }
    }
    saw_hyphen
}

/// `true` when an HTML element with this local name may host a shadow tree.
///
/// Spec: WHATWG DOM §4.8, valid shadow host name.
#[must_use]
pub(crate) fn valid_shadow_host_name(name: &str) -> bool {
    const HOSTS: [&str; 18] = [
        "article",
        "aside",
        "blockquote",
        "body",
        "div",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "main",
        "nav",
        "p",
        "section",
        "span",
    ];
    valid_custom_element_name(name) || HOSTS.contains(&name)
}

/// ASCII-lowercase copy. Non-ASCII bytes are unchanged.
#[must_use]
pub(crate) fn ascii_lowercase(name: &str) -> String {
    let mut lowered = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_uppercase() {
            lowered.push(character.to_ascii_lowercase());
        } else {
            lowered.push(character);
        }
    }
    lowered
}

fn is_forbidden_element_char(character: char) -> bool {
    matches!(
        character,
        '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '>'
    )
}

fn is_forbidden_attribute_char(character: char) -> bool {
    matches!(
        character,
        '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '=' | '>'
    )
}

fn is_pcen(character: char) -> bool {
    if matches!(character, '-' | '.' | '_' | '\u{00B7}')
        || character.is_ascii_digit()
        || character.is_ascii_lowercase()
    {
        return true;
    }
    let code = u32::from(character);
    matches!(
        code,
        0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x037D
            | 0x037F..=0x1FFF
            | 0x200C..=0x200D
            | 0x203F..=0x2040
            | 0x2070..=0x218F
            | 0x2C00..=0x2FEF
            | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD
            | 0x10000..=0xEFFFF
    )
}

/// `true` when `name` matches the XML 1.0 Fifth Edition `Name` production.
///
/// Spec: XML 1.0 §2.3 `[5] Name ::= NameStartChar (NameChar)*`, used by WHATWG
/// DOM §4.5 `Document.createProcessingInstruction`.
#[must_use]
pub(crate) fn valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_name_start_char(first) && chars.all(is_xml_name_char)
}

fn is_xml_name_start_char(character: char) -> bool {
    if character.is_ascii_alphabetic() || matches!(character, ':' | '_') {
        return true;
    }
    let code = u32::from(character);
    matches!(
        code,
        0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x02FF
            | 0x0370..=0x037D
            | 0x037F..=0x1FFF
            | 0x200C..=0x200D
            | 0x2070..=0x218F
            | 0x2C00..=0x2FEF
            | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD
            | 0x10000..=0xEFFFF
    )
}

fn is_xml_name_char(character: char) -> bool {
    if is_xml_name_start_char(character)
        || character.is_ascii_digit()
        || matches!(character, '-' | '.' | '\u{00B7}')
    {
        return true;
    }
    let code = u32::from(character);
    matches!(code, 0x0300..=0x036F | 0x203F..=0x2040)
}

/// `true` when every character of `value` is in XML's `Char` production, the set
/// a processing instruction's pseudo-attribute value may contain.
///
/// Spec: W3C XML 1.0 §2.2 (`Char`); WHATWG DOM §4.15 with WICG
/// declarative-partial-updates (`ProcessingInstruction` attributes). Excluded are
/// NUL and the C0 controls other than tab, line feed, and carriage return, lone
/// surrogates, and the `FFFE`/`FFFF` noncharacters.
#[must_use]
pub(crate) fn valid_xml_char_value(value: &str) -> bool {
    value.chars().all(is_xml_char)
}

/// One XML `Char`.
fn is_xml_char(character: char) -> bool {
    let code = u32::from(character);
    matches!(code, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x0010_FFFF)
}

/// Parses the pseudo-attributes out of a processing instruction's data.
///
/// Spec: W3C XML 1.0 §2.6 (`PseudoAtts`) with WICG declarative-partial-updates:
/// the whole data must match `(S* Name S* "=" S* '"' value '"')*`, where a value
/// may not contain a raw `"`, `<`, or `>`, and `&` only starts one of the four
/// XML escapes. Any violation makes the instruction report no attributes at all.
/// Duplicate names are a violation too.
#[must_use]
pub(crate) fn parse_pseudo_attributes(data: &str) -> Vec<(String, String)> {
    // A character outside XML's `Char` (a raw NUL, say) makes the whole data
    // unparsable, because the data itself is character data of an XML document.
    if !valid_xml_char_value(data) {
        return Vec::new();
    }
    let mut rest = data;
    let mut pairs: Vec<(String, String)> = Vec::new();
    loop {
        rest = rest.trim_start_matches(is_xml_space);
        if rest.is_empty() {
            return pairs;
        }
        let name_end = rest
            .find(|character: char| is_xml_space(character) || character == '=')
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if !valid_xml_name(name) {
            return Vec::new();
        }
        let mut after = rest[name_end..].trim_start_matches(is_xml_space);
        let Some(quoted) = after.strip_prefix('=') else {
            return Vec::new();
        };
        after = quoted.trim_start_matches(is_xml_space);
        // Either quote character delimits a value, matching xml-stylesheet data
        // that was written by hand; the closing quote must be the same one.
        let (quoted, terminator) = match after.strip_prefix('"') {
            Some(rest) => (rest, '"'),
            None => match after.strip_prefix('\'') {
                Some(rest) => (rest, '\''),
                None => return Vec::new(),
            },
        };
        let Some((value, tail)) = unescape_pseudo_attribute(quoted, terminator) else {
            return Vec::new();
        };
        // Spec: W3C XML 1.0 §2.6 — pseudo-attributes are separated by `S`, so a
        // closing quote must be followed by whitespace or the end of the data.
        if tail.chars().next().is_some_and(|next| !is_xml_space(next)) {
            return Vec::new();
        }
        if pairs.iter().any(|(existing, _)| existing == name) {
            return Vec::new();
        }
        pairs.push((name.to_owned(), value));
        rest = tail;
    }
}

/// One `S` character of XML.
fn is_xml_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\r')
}

/// Reads a quoted pseudo-attribute value up to its closing `"`, decoding the four
/// XML escapes. Returns the value and the remaining input after the quote.
fn unescape_pseudo_attribute(input: &str, terminator: char) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut rest = input;
    loop {
        let character = rest.chars().next()?;
        match character {
            '"' | '\'' if character == terminator => return Some((value, &rest[1..])),
            // A literal `>` needs no escape in a value; a literal `<` does.
            '<' => return None,
            '&' => {
                // Spec: W3C XML 1.0 §4.6 — the five predefined entities and
                // numeric character references are the only escapes a value may
                // carry.
                let decoded = rest
                    .strip_prefix("&amp;")
                    .map(|tail| ('&', tail))
                    .or_else(|| rest.strip_prefix("&quot;").map(|tail| ('"', tail)))
                    .or_else(|| rest.strip_prefix("&lt;").map(|tail| ('<', tail)))
                    .or_else(|| rest.strip_prefix("&gt;").map(|tail| ('>', tail)))
                    .or_else(|| rest.strip_prefix("&apos;").map(|tail| ('\'', tail)));
                if let Some((character, tail)) = decoded {
                    value.push(character);
                    rest = tail;
                    continue;
                }
                let (character, tail) = numeric_character_reference(rest)?;
                value.push(character);
                rest = tail;
            }
            other => {
                value.push(other);
                rest = &rest[other.len_utf8()..];
            }
        }
    }
}

/// Reads `&#NNN;` or `&#xHHH;` at the start of `input`.
///
/// Spec: W3C XML 1.0 §4.1 — only a lowercase `x` introduces hex, the digits are
/// required, and the referenced character must itself be an XML `Char` (so `&#0;`,
/// a surrogate, or a noncharacter is an error rather than a replacement).
fn numeric_character_reference(input: &str) -> Option<(char, &str)> {
    let body = input.strip_prefix("&#")?;
    let (digits, radix) = match body.strip_prefix('x') {
        Some(hex) => (hex, 16),
        None => (body, 10),
    };
    let end = digits
        .find(|character: char| !character.is_digit(radix) || (character == 'x' && radix == 16))
        .unwrap_or(digits.len());
    if end == 0 || digits[end..].chars().next()? != ';' {
        return None;
    }
    let code = u32::from_str_radix(&digits[..end], radix).ok()?;
    let character = char::from_u32(code)?;
    if !is_xml_char(character) {
        return None;
    }
    Some((character, &digits[end + 1..]))
}

/// Serializes `pairs` into processing instruction data: single-space separated
/// `name="value"` with the four XML escapes applied to the value.
#[must_use]
pub(crate) fn serialize_pseudo_attributes(pairs: &[(String, String)]) -> String {
    let mut data = String::new();
    for (position, (name, value)) in pairs.iter().enumerate() {
        if position > 0 {
            data.push(' ');
        }
        data.push_str(name);
        data.push_str("=\"");
        for character in value.chars() {
            match character {
                '&' => data.push_str("&amp;"),
                '"' => data.push_str("&quot;"),
                '<' => data.push_str("&lt;"),
                '>' => data.push_str("&gt;"),
                other => data.push(other),
            }
        }
        data.push('"');
    }
    data
}
