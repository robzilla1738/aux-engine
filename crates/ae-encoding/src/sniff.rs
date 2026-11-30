//! HTML byte-stream encoding prescan.
//!
//! This module implements the byte-oriented prescan, including the exact 1024-byte
//! end condition, XML-declaration fallback, `<meta charset>` handling, and the
//! `http-equiv="content-type"` extraction algorithm.
//!
//! Spec: WHATWG HTML §13.2.3.2 (Determining the character encoding) and
//! WHATWG HTML §2.5.3 (Extracting character encodings from `meta` elements).

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED};

use crate::labels::encoding_for_label_bytes;

/// Maximum number of bytes examined by the HTML encoding prescan.
///
/// Spec: WHATWG HTML §13.2.3.2 (`prescan a byte stream to determine its encoding`).
pub const META_PRESCAN_BYTE_LIMIT: usize = 1024;

/// Where a prescan encoding declaration was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrescanSource {
    /// A case-sensitive UTF-16 XML declaration prefix (`<?x` in UTF-16).
    Utf16XmlDeclaration,
    /// A `<meta charset=...>` or pragma `<meta http-equiv=content-type content=...>`.
    Meta,
    /// The XML declaration fallback (`<?xml ... encoding=...?>`).
    XmlDeclaration,
}

/// Result of the HTML byte-stream encoding prescan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrescanResult {
    /// Canonical WHATWG encoding selected by the prescan.
    pub encoding: &'static Encoding,
    /// Mechanism that produced the encoding.
    pub source: PrescanSource,
}

/// Runs the HTML `<meta charset>` prescan over at most the first 1024 bytes.
///
/// UTF-16BE/LE declarations are normalized to UTF-8 and `x-user-defined` to
/// windows-1252 exactly as required for HTML. If the scan reaches its end condition
/// without a meta hit, the XML-declaration fallback is applied to the same bytes.
///
/// Spec: WHATWG HTML §13.2.3.2 (`prescan a byte stream to determine its encoding`).
#[must_use]
pub fn prescan_byte_stream(bytes: &[u8]) -> Option<PrescanResult> {
    let end = bytes.len().min(META_PRESCAN_BYTE_LIMIT);
    let input = &bytes[..end];

    if input.starts_with(&[0x3C, 0x00, 0x3F, 0x00, 0x78, 0x00]) {
        return Some(PrescanResult {
            encoding: UTF_16LE,
            source: PrescanSource::Utf16XmlDeclaration,
        });
    }
    if input.starts_with(&[0x00, 0x3C, 0x00, 0x3F, 0x00, 0x78]) {
        return Some(PrescanResult {
            encoding: UTF_16BE,
            source: PrescanSource::Utf16XmlDeclaration,
        });
    }

    match scan_loop(input) {
        ScanOutcome::Encoding(encoding) => Some(PrescanResult {
            encoding,
            source: PrescanSource::Meta,
        }),
        ScanOutcome::Exhausted => xml_encoding(input).map(|encoding| PrescanResult {
            encoding,
            source: PrescanSource::XmlDeclaration,
        }),
    }
}

/// Compatibility alias for callers that specifically need the 1024-byte meta prescan.
///
/// Spec: WHATWG HTML §13.2.3.2.
#[must_use]
pub fn prescan_meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    prescan_byte_stream(bytes).map(|result| result.encoding)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanOutcome {
    Encoding(&'static Encoding),
    Exhausted,
}

fn scan_loop(input: &[u8]) -> ScanOutcome {
    let mut position = 0usize;
    while position < input.len() {
        if starts_with_bytes(input, position, b"<!--") {
            match find_comment_end(input, position) {
                Some(end_gt) => position = end_gt,
                None => return ScanOutcome::Exhausted,
            }
        } else if is_meta_start(input, position) {
            position = position.saturating_add(5);
            match scan_meta_tag(input, position) {
                MetaScan::Encoding(encoding) => return ScanOutcome::Encoding(encoding),
                MetaScan::Continue(next_position) => position = next_position,
                MetaScan::Exhausted => return ScanOutcome::Exhausted,
            }
        } else if is_tag_start_to_skip(input, position) {
            position = advance_after_tag_name(input, position);
            loop {
                match get_attribute(input, position) {
                    AttributeRead::Attribute(_, next) => position = next,
                    AttributeRead::NoAttribute(_) => break,
                    AttributeRead::Exhausted => return ScanOutcome::Exhausted,
                }
            }
        } else if starts_with_bytes(input, position, b"<!")
            || starts_with_bytes(input, position, b"</")
            || starts_with_bytes(input, position, b"<?")
        {
            match find_byte(input, position.saturating_add(2), b'>') {
                Some(gt) => position = gt,
                None => return ScanOutcome::Exhausted,
            }
        }

        position = position.saturating_add(1);
    }
    ScanOutcome::Exhausted
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaScan {
    Encoding(&'static Encoding),
    Continue(usize),
    Exhausted,
}

fn scan_meta_tag(input: &[u8], start: usize) -> MetaScan {
    let mut position = start;
    let mut attribute_names: Vec<Vec<u8>> = Vec::new();
    let mut got_pragma = false;
    let mut need_pragma: Option<bool> = None;
    let mut charset: Option<Option<&'static Encoding>> = None;

    loop {
        let (name, value, next) = match get_attribute(input, position) {
            AttributeRead::Attribute(attribute, next) => (attribute.name, attribute.value, next),
            AttributeRead::NoAttribute(next) => {
                position = next;
                break;
            }
            AttributeRead::Exhausted => return MetaScan::Exhausted,
        };
        position = next;

        if attribute_names.iter().any(|seen| seen == &name) {
            continue;
        }
        attribute_names.push(name.clone());

        if name == b"http-equiv" {
            if value == b"content-type" {
                got_pragma = true;
            }
        } else if name == b"content" {
            if charset.is_none()
                && let Some(encoding) = extract_meta_charset(&value)
            {
                charset = Some(Some(encoding));
                need_pragma = Some(true);
            }
        } else if name == b"charset" {
            charset = Some(encoding_for_label_bytes(&value));
            need_pragma = Some(false);
        }
    }

    let Some(needed) = need_pragma else {
        return MetaScan::Continue(position);
    };
    if needed && !got_pragma {
        return MetaScan::Continue(position);
    }
    let Some(Some(encoding)) = charset else {
        return MetaScan::Continue(position);
    };

    let normalized = if encoding == UTF_16BE || encoding == UTF_16LE {
        UTF_8
    } else if encoding == X_USER_DEFINED {
        WINDOWS_1252
    } else {
        encoding
    };
    MetaScan::Encoding(normalized)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Attribute {
    name: Vec<u8>,
    value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttributeRead {
    Attribute(Attribute, usize),
    NoAttribute(usize),
    Exhausted,
}

/// Reads one attribute using HTML's prescan-specific tokenizer.
///
/// Spec: WHATWG HTML §13.2.3.2 (`get an attribute`).
fn get_attribute(input: &[u8], start: usize) -> AttributeRead {
    let mut position = start;
    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) || byte == b'/' {
            position = position.saturating_add(1);
        } else {
            break;
        }
    }

    let Some(&first) = input.get(position) else {
        return AttributeRead::Exhausted;
    };
    if first == b'>' {
        return AttributeRead::NoAttribute(position);
    }

    let mut name = Vec::new();
    let mut value = Vec::new();

    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if byte == b'=' && !name.is_empty() {
            position = position.saturating_add(1);
            break;
        }
        if is_html_space(byte) {
            return finish_space_separated_attribute(input, position, name);
        }
        if byte == b'/' || byte == b'>' {
            return AttributeRead::Attribute(
                Attribute {
                    name,
                    value: String::new().into_bytes(),
                },
                position,
            );
        }
        name.push(ascii_lower(byte));
        position = position.saturating_add(1);
    }

    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) {
            position = position.saturating_add(1);
        } else {
            break;
        }
    }

    let Some(&first_value_byte) = input.get(position) else {
        return AttributeRead::Exhausted;
    };

    if first_value_byte == b'>' {
        return AttributeRead::Attribute(
            Attribute {
                name,
                value: String::new().into_bytes(),
            },
            position,
        );
    }

    if first_value_byte == b'"' || first_value_byte == b'\'' {
        let quote = first_value_byte;
        position = position.saturating_add(1);
        loop {
            let Some(&byte) = input.get(position) else {
                return AttributeRead::Exhausted;
            };
            if byte == quote {
                return AttributeRead::Attribute(
                    Attribute { name, value },
                    position.saturating_add(1),
                );
            }
            value.push(ascii_lower(byte));
            position = position.saturating_add(1);
        }
    }

    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) || byte == b'>' {
            return AttributeRead::Attribute(Attribute { name, value }, position);
        }
        value.push(ascii_lower(byte));
        position = position.saturating_add(1);
    }
}

fn finish_space_separated_attribute(input: &[u8], start: usize, name: Vec<u8>) -> AttributeRead {
    let mut position = start;
    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) {
            position = position.saturating_add(1);
        } else {
            break;
        }
    }

    let Some(&byte) = input.get(position) else {
        return AttributeRead::Exhausted;
    };
    if byte != b'=' {
        return AttributeRead::Attribute(
            Attribute {
                name,
                value: Vec::new(),
            },
            position,
        );
    }

    position = position.saturating_add(1);
    parse_attribute_value(input, position, name)
}

fn parse_attribute_value(input: &[u8], start: usize, name: Vec<u8>) -> AttributeRead {
    let mut position = start;
    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) {
            position = position.saturating_add(1);
        } else {
            break;
        }
    }

    let Some(&first) = input.get(position) else {
        return AttributeRead::Exhausted;
    };
    let mut value = Vec::new();

    if first == b'"' || first == b'\'' {
        let quote = first;
        position = position.saturating_add(1);
        loop {
            let Some(&byte) = input.get(position) else {
                return AttributeRead::Exhausted;
            };
            if byte == quote {
                return AttributeRead::Attribute(
                    Attribute { name, value },
                    position.saturating_add(1),
                );
            }
            value.push(ascii_lower(byte));
            position = position.saturating_add(1);
        }
    } else if first == b'>' {
        return AttributeRead::Attribute(
            Attribute {
                name,
                value: Vec::new(),
            },
            position,
        );
    }

    loop {
        let Some(&byte) = input.get(position) else {
            return AttributeRead::Exhausted;
        };
        if is_html_space(byte) || byte == b'>' {
            return AttributeRead::Attribute(Attribute { name, value }, position);
        }
        value.push(ascii_lower(byte));
        position = position.saturating_add(1);
    }
}

/// Extracts a charset from a meta `content` attribute value.
///
/// Spec: WHATWG HTML §2.5.3 (`extracting a character encoding from a meta element`).
#[must_use]
pub fn extract_meta_charset(input: &[u8]) -> Option<&'static Encoding> {
    let mut position = 0usize;
    loop {
        position = find_ascii_case_insensitive(input, position, b"charset")?;
        position = position.saturating_add(b"charset".len());

        while input.get(position).is_some_and(|byte| is_html_space(*byte)) {
            position = position.saturating_add(1);
        }

        match input.get(position) {
            Some(b'=') => {
                position = position.saturating_add(1);
                break;
            }
            Some(_) => {
                // The algorithm jumps back just before the non-equals byte; since the
                // finder increments forward, keeping the same position is equivalent.
            }
            None => return None,
        }
    }

    while input.get(position).is_some_and(|byte| is_html_space(*byte)) {
        position = position.saturating_add(1);
    }

    let first = *input.get(position)?;
    if first == b'"' || first == b'\'' {
        let quote_end = find_byte(input, position.saturating_add(1), first)?;
        return encoding_for_label_bytes(&input[position.saturating_add(1)..quote_end]);
    }

    let mut end = position;
    while let Some(&byte) = input.get(end) {
        if is_html_space(byte) || byte == b';' {
            break;
        }
        end = end.saturating_add(1);
    }
    encoding_for_label_bytes(&input[position..end])
}

/// Applies the XML declaration fallback used when the meta prescan is exhausted.
///
/// Spec: WHATWG HTML §13.2.3.2 (`get an XML encoding`).
#[must_use]
pub fn xml_encoding(input: &[u8]) -> Option<&'static Encoding> {
    if !input.starts_with(b"<?xml") {
        return None;
    }
    let declaration_end = find_byte(input, b"<?xml".len(), b'>')?;
    let encoding_start =
        find_ascii_case_insensitive(&input[..declaration_end], b"<?xml".len(), b"encoding")?;
    let mut position = encoding_start.saturating_add(b"encoding".len());

    while input.get(position).is_some_and(|byte| *byte <= 0x20) {
        position = position.saturating_add(1);
    }
    if input.get(position) != Some(&b'=') {
        return None;
    }
    position = position.saturating_add(1);
    while input.get(position).is_some_and(|byte| *byte <= 0x20) {
        position = position.saturating_add(1);
    }

    let quote = *input.get(position)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    position = position.saturating_add(1);
    let end = find_byte(input, position, quote)?;
    let label = input.get(position..end)?;
    if label.iter().any(|byte| *byte <= 0x20) {
        return None;
    }
    let encoding = encoding_for_label_bytes(label)?;
    if encoding == UTF_16BE || encoding == UTF_16LE {
        Some(UTF_8)
    } else {
        Some(encoding)
    }
}

fn starts_with_bytes(input: &[u8], position: usize, prefix: &[u8]) -> bool {
    input
        .get(position..position.saturating_add(prefix.len()))
        .is_some_and(|candidate| candidate == prefix)
}

fn is_meta_start(input: &[u8], position: usize) -> bool {
    input.get(position) == Some(&b'<')
        && input
            .get(position.saturating_add(1))
            .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'm'))
        && input
            .get(position.saturating_add(2))
            .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'e'))
        && input
            .get(position.saturating_add(3))
            .is_some_and(|byte| byte.eq_ignore_ascii_case(&b't'))
        && input
            .get(position.saturating_add(4))
            .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'a'))
        && input
            .get(position.saturating_add(5))
            .is_some_and(|byte| is_html_space(*byte) || *byte == b'/')
}

fn is_tag_start_to_skip(input: &[u8], position: usize) -> bool {
    if input.get(position) != Some(&b'<') {
        return false;
    }
    let alpha_position = if input.get(position.saturating_add(1)) == Some(&b'/') {
        position.saturating_add(2)
    } else {
        position.saturating_add(1)
    };
    input
        .get(alpha_position)
        .is_some_and(u8::is_ascii_alphabetic)
}

fn advance_after_tag_name(input: &[u8], start: usize) -> usize {
    let mut position = start.saturating_add(1);
    while let Some(&byte) = input.get(position) {
        if is_html_space(byte) || byte == b'>' {
            break;
        }
        position = position.saturating_add(1);
    }
    position
}

fn find_comment_end(input: &[u8], start: usize) -> Option<usize> {
    let mut position = start.saturating_add(4);
    while position.saturating_add(2) < input.len() {
        if input.get(position) == Some(&b'-')
            && input.get(position.saturating_add(1)) == Some(&b'-')
            && input.get(position.saturating_add(2)) == Some(&b'>')
        {
            return Some(position.saturating_add(2));
        }
        position = position.saturating_add(1);
    }
    None
}

fn find_byte(input: &[u8], start: usize, needle: u8) -> Option<usize> {
    let mut position = start;
    while let Some(&byte) = input.get(position) {
        if byte == needle {
            return Some(position);
        }
        position = position.saturating_add(1);
    }
    None
}

fn find_ascii_case_insensitive(input: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(start.min(input.len()));
    }
    let mut position = start;
    while position.saturating_add(needle.len()) <= input.len() {
        let candidate = input.get(position..position.saturating_add(needle.len()))?;
        if candidate.eq_ignore_ascii_case(needle) {
            return Some(position);
        }
        position = position.saturating_add(1);
    }
    None
}

const fn ascii_lower(byte: u8) -> u8 {
    if byte.is_ascii_uppercase() {
        byte + 0x20
    } else {
        byte
    }
}

const fn is_html_space(byte: u8) -> bool {
    matches!(byte, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[cfg(test)]
mod tests {
    use encoding_rs::{SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};

    use super::*;

    #[test]
    fn detects_utf16_xml_declaration_prefixes() {
        assert_eq!(
            prescan_byte_stream(&[0x3C, 0, 0x3F, 0, 0x78, 0]).map(|result| result.encoding),
            Some(UTF_16LE)
        );
        assert_eq!(
            prescan_byte_stream(&[0, 0x3C, 0, 0x3F, 0, 0x78]).map(|result| result.encoding),
            Some(UTF_16BE)
        );
    }

    #[test]
    fn finds_meta_charset_within_1024_bytes() {
        let input = b"<!doctype html><title>x</title><META charset='Shift_JIS'><body>";
        let result = prescan_byte_stream(input);
        assert_eq!(result.map(|hit| hit.encoding), Some(SHIFT_JIS));
        assert_eq!(result.map(|hit| hit.source), Some(PrescanSource::Meta));
    }

    #[test]
    fn requires_pragma_pair_for_content_type_charset() {
        let missing_pragma = br#"<meta content="text/html; charset=windows-1251">"#;
        assert_eq!(prescan_byte_stream(missing_pragma), None);

        let paired =
            br#"<meta http-equiv="content-type" content="text/html; charset=windows-1251">"#;
        assert_eq!(
            prescan_byte_stream(paired).map(|hit| hit.encoding),
            Some(encoding_for_label_bytes(b"windows-1251").unwrap_or(WINDOWS_1252))
        );
    }

    #[test]
    fn normalizes_utf16_meta_and_x_user_defined() {
        assert_eq!(
            prescan_byte_stream(br#"<meta charset="utf-16le">"#).map(|hit| hit.encoding),
            Some(UTF_8)
        );
        assert_eq!(
            prescan_byte_stream(br#"<meta charset="x-user-defined">"#).map(|hit| hit.encoding),
            Some(WINDOWS_1252)
        );
    }

    #[test]
    fn ignores_duplicate_attributes_and_later_meta() {
        let input = br#"<meta charset="utf-8" charset="shift_jis"><meta charset="shift_jis">"#;
        assert_eq!(
            prescan_byte_stream(input).map(|hit| hit.encoding),
            Some(UTF_8)
        );
    }

    #[test]
    fn honors_1024_byte_end_condition() {
        let mut input = vec![b' '; 1023];
        input.extend_from_slice(br"<meta charset=utf-8>");
        assert_eq!(prescan_byte_stream(&input), None);

        let mut within = vec![b' '; 1000];
        within.extend_from_slice(br"<meta charset=utf-8>");
        assert_eq!(
            prescan_byte_stream(&within).map(|hit| hit.encoding),
            Some(UTF_8)
        );
    }

    #[test]
    fn applies_xml_encoding_fallback() {
        assert_eq!(
            prescan_byte_stream(br#"<?xml version="1.0" encoding="Shift_JIS"?><html/>"#)
                .map(|hit| hit.encoding),
            Some(SHIFT_JIS)
        );
        assert_eq!(
            prescan_byte_stream(br#"<?xml version="1.0" encoding="utf-16be"?>"#)
                .map(|hit| hit.encoding),
            Some(UTF_8)
        );
    }

    #[test]
    fn extracts_meta_content_charsets() {
        assert_eq!(
            extract_meta_charset(b"text/html; charset=shift_jis"),
            Some(SHIFT_JIS)
        );
        assert_eq!(
            extract_meta_charset(b"text/html; charset = 'shift_jis' ; x"),
            Some(SHIFT_JIS)
        );
        assert_eq!(
            extract_meta_charset(br#"text/html; charset="shift_jis"; x"#),
            Some(SHIFT_JIS)
        );
        assert_eq!(extract_meta_charset(b"text/html; charset"), None);
        assert_eq!(extract_meta_charset(b"text/html; charset=\""), None);
    }
}
