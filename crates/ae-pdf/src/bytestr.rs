//! PDF literal and hex strings. Spec: ISO 32000-1 §7.3.4.

use crate::error::PdfError;

const MAX_STRING_BYTES: usize = 65_536;

pub(crate) fn read_literal(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, PdfError> {
    if bytes.get(*pos) != Some(&b'(') {
        return Err(PdfError::Invalid("string"));
    }
    *pos += 1;
    let mut out = Vec::new();
    let mut depth = 1_u32;
    while depth > 0 {
        let byte = *bytes.get(*pos).ok_or(PdfError::Truncated("string"))?;
        *pos += 1;
        if byte == b'\\' {
            push_escape(bytes, pos, &mut out)?;
            continue;
        }
        if byte == b'(' {
            depth += 1;
            push_byte(&mut out, b'(')?;
            continue;
        }
        if byte == b')' {
            depth -= 1;
            if depth > 0 {
                push_byte(&mut out, b')')?;
            }
            continue;
        }
        push_byte(&mut out, byte)?;
    }
    Ok(out)
}

fn push_escape(bytes: &[u8], pos: &mut usize, out: &mut Vec<u8>) -> Result<(), PdfError> {
    let byte = *bytes.get(*pos).ok_or(PdfError::Truncated("string"))?;
    *pos += 1;
    match byte {
        b'n' => push_byte(out, b'\n'),
        b'r' => push_byte(out, b'\r'),
        b't' => push_byte(out, b'\t'),
        b'b' => push_byte(out, 0x08),
        b'f' => push_byte(out, 0x0c),
        b'(' | b')' | b'\\' => push_byte(out, byte),
        b'\n' => Ok(()),
        b'\r' => {
            if bytes.get(*pos) == Some(&b'\n') {
                *pos += 1;
            }
            Ok(())
        }
        b'0'..=b'7' => {
            let mut value = u16::from(byte - b'0');
            for _ in 0..2 {
                let Some(next) = bytes.get(*pos).copied() else {
                    break;
                };
                if !next.is_ascii_digit() || next > b'7' {
                    break;
                }
                *pos += 1;
                value = value * 8 + u16::from(next - b'0');
            }
            push_byte(
                out,
                u8::try_from(value & 0xff).map_err(|_| PdfError::Invalid("string"))?,
            )
        }
        other => push_byte(out, other),
    }
}

fn push_byte(out: &mut Vec<u8>, byte: u8) -> Result<(), PdfError> {
    if out.len() >= MAX_STRING_BYTES {
        return Err(PdfError::Limit("string"));
    }
    out.push(byte);
    Ok(())
}

pub(crate) fn read_hex(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, PdfError> {
    if bytes.get(*pos) != Some(&b'<') {
        return Err(PdfError::Invalid("hex string"));
    }
    *pos += 1;
    let mut nibbles = Vec::new();
    loop {
        let byte = *bytes.get(*pos).ok_or(PdfError::Truncated("hex string"))?;
        *pos += 1;
        if byte == b'>' {
            break;
        }
        if is_ws(byte) {
            continue;
        }
        if nibbles.len() >= MAX_STRING_BYTES * 2 {
            return Err(PdfError::Limit("string"));
        }
        nibbles.push(hex_nibble(byte)?);
    }
    if !nibbles.len().is_multiple_of(2) {
        nibbles.push(0);
    }
    let mut out = Vec::with_capacity(nibbles.len() / 2);
    let mut index = 0_usize;
    while index < nibbles.len() {
        let hi = *nibbles.get(index).ok_or(PdfError::Invalid("hex string"))?;
        let lo = *nibbles
            .get(index + 1)
            .ok_or(PdfError::Invalid("hex string"))?;
        out.push((hi << 4) | lo);
        index += 2;
    }
    Ok(out)
}

pub(crate) fn decode_pdf_text(bytes: &[u8]) -> Result<String, PdfError> {
    if bytes.len() >= 2 && bytes.first() == Some(&0xFE) && bytes.get(1) == Some(&0xFF) {
        return decode_utf16_be(bytes);
    }
    Ok(bytes.iter().map(|byte| char::from(*byte)).collect())
}

fn decode_utf16_be(bytes: &[u8]) -> Result<String, PdfError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(PdfError::Invalid("utf-16"));
    }
    let mut units = Vec::new();
    let mut index = 2_usize;
    while index < bytes.len() {
        let hi = *bytes.get(index).ok_or(PdfError::Invalid("utf-16"))?;
        let lo = *bytes.get(index + 1).ok_or(PdfError::Invalid("utf-16"))?;
        units.push(u16::from_be_bytes([hi, lo]));
        index += 2;
    }
    let mut text = String::new();
    let mut index = 0_usize;
    while index < units.len() {
        let unit = *units.get(index).ok_or(PdfError::Invalid("utf-16"))?;
        index += 1;
        if (0xD800..=0xDBFF).contains(&unit) {
            let low = *units.get(index).ok_or(PdfError::Invalid("utf-16"))?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(PdfError::Invalid("utf-16"));
            }
            index += 1;
            let code = 0x1_0000 + (u32::from(unit - 0xD800) << 10) + u32::from(low - 0xDC00);
            text.push(char::from_u32(code).ok_or(PdfError::Invalid("utf-16"))?);
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return Err(PdfError::Invalid("utf-16"));
        } else {
            text.push(char::from_u32(u32::from(unit)).ok_or(PdfError::Invalid("utf-16"))?);
        }
    }
    Ok(text)
}

fn hex_nibble(byte: u8) -> Result<u8, PdfError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PdfError::Invalid("hex string")),
    }
}

pub(crate) fn is_ws(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | b'\r' | 0x0c | b' ')
}
