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
