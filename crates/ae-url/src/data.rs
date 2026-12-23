//! `data:` URLs.

use crate::{Url, percent_decode_bytes};

/// Parses an RFC 2397 `data:` URL into its content type and decoded raw bytes.
///
/// Spec: RFC 2397 (`data:[<mediatype>][;<parameter>...][;base64],<data>`) and
/// WHATWG Fetch (`data:` URLs).
///
/// # Errors
/// Returns a static diagnostic string when the URL scheme is not `data`, lacks
/// a comma delimiter, or contains an invalid base64 payload.
pub fn parse_data_url_bytes(text: &str) -> Result<(String, Vec<u8>), &'static str> {
    let url = Url::parse(text).map_err(|_| "the source is not a valid URL")?;
    if url.scheme() != "data" {
        return Err("the source scheme is not data");
    }
    let (metadata, after_comma) = text.split_once(',').ok_or("the data: URL has no comma")?;
    let payload = after_comma
        .split_once('#')
        .map_or(after_comma, |(data, _fragment)| data);
    let after_scheme = metadata.get(5..).unwrap_or_default();
    let mut parts = after_scheme.split(';');
    let first = parts.next().map(str::trim).unwrap_or_default();
    let mut base64 = false;
    let mut params = Vec::new();
    for parameter in parts {
        let trimmed = parameter.trim();
        if trimmed.eq_ignore_ascii_case("base64") {
            base64 = true;
        } else if !trimmed.is_empty() {
            params.push(trimmed);
        }
    }
    let mut mime = if first.is_empty() {
        "text/plain".to_owned()
    } else {
        first.to_ascii_lowercase()
    };
    for param in params {
        mime.push(';');
        mime.push_str(param);
    }
    let bytes = if base64 {
        forgiving_base64_decode(payload).ok_or("the base64 payload is invalid")?
    } else {
        percent_decode_bytes(payload.as_bytes())
    };
    Ok((mime, bytes))
}

/// Decodes standard base64 with the leniency `data:` URLs require.
///
/// Spec: WHATWG Infra Standard, "forgiving-base64 decode"; RFC 4648 §4 for the
/// alphabet and padding. ASCII whitespace is ignored, padding is optional, and a
/// length congruent to one modulo four is a failure. Unused trailing bits are
/// ignored, as the forgiving algorithm specifies.
fn forgiving_base64_decode(input: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|byte| !is_ascii_whitespace_byte(*byte))
        .collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    let body: &[u8] = if cleaned.len().is_multiple_of(4) {
        cleaned
            .strip_suffix(b"==")
            .or_else(|| cleaned.strip_suffix(b"="))
            .unwrap_or(&cleaned)
    } else {
        &cleaned
    };
    if body.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() / 4 * 3 + 2);
    for group in body.chunks(4) {
        let first = sextet(group.first().copied()?)?;
        let second = sextet(*group.get(1)?)?;
        let mut triple = u32::from(first) << 18 | u32::from(second) << 12;
        if let Some(third) = group.get(2) {
            triple |= u32::from(sextet(*third)?) << 6;
        }
        if let Some(fourth) = group.get(3) {
            triple |= u32::from(sextet(*fourth)?);
        }
        let [_, high, middle, low] = triple.to_be_bytes();
        out.push(high);
        if group.len() >= 3 {
            out.push(middle);
        }
        if group.len() == 4 {
            out.push(low);
        }
    }
    Some(out)
}

/// One base64 sextet, or `None` outside the RFC 4648 §4 alphabet.
fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Infra's ASCII whitespace: TAB, LF, FF, CR, and SPACE.
const fn is_ascii_whitespace_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}
