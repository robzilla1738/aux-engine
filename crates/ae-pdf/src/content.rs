//! PDF content-stream text showing operators.
//!
//! Spec: ISO 32000-1 §7.8.2 and §9.4.3 (`Tj`, `TJ`, `'`, `"`, `T*`).
//! Bytes without a UTF-16 BOM are treated as Latin-1. There is no `ToUnicode` map.

use crate::bytestr::{decode_pdf_text, is_ws, read_hex, read_literal};
use crate::error::PdfError;

#[derive(Debug)]
enum Operand {
    Number,
    Bytes(Vec<u8>),
    Array(Vec<Operand>),
}

/// Text drawn by showing operators, in content-stream order.
pub(crate) fn shown_text(content: &[u8]) -> Result<String, PdfError> {
    let mut pos = 0_usize;
    let mut stack = Vec::new();
    let mut text = String::new();
    while pos < content.len() {
        skip_ws_comments(content, &mut pos)?;
        let Some(byte) = content.get(pos).copied() else {
            break;
        };
        if byte == b'(' {
            stack.push(Operand::Bytes(read_literal(content, &mut pos)?));
            continue;
        }
        if byte == b'<' {
            if content.get(pos + 1) == Some(&b'<') {
                return Err(PdfError::Unsupported("content dictionary"));
            }
            stack.push(Operand::Bytes(read_hex(content, &mut pos)?));
            continue;
        }
        if byte == b'[' {
            stack.push(read_array(content, &mut pos, 0)?);
            continue;
        }
        if byte == b']' || byte == b'>' || byte == b')' {
            return Err(PdfError::Invalid("content"));
        }
        if is_number_start(byte) {
            skip_number(content, &mut pos)?;
            stack.push(Operand::Number);
            continue;
        }
        if byte == b'/' {
            skip_name(content, &mut pos)?;
            continue;
        }
        let word = read_word(content, &mut pos)?;
        apply_operator(&word, &mut stack, &mut text)?;
    }
    Ok(text)
}

fn apply_operator(word: &str, stack: &mut Vec<Operand>, text: &mut String) -> Result<(), PdfError> {
    match word {
        "Tj" => append_shown(text, &pop_bytes(stack)?)?,
        "'" | "\"" => {
            text.push('\n');
            append_shown(text, &pop_bytes(stack)?)?;
        }
        "TJ" => {
            let Operand::Array(items) = pop(stack)? else {
                return Err(PdfError::Invalid("TJ"));
            };
            for item in items {
                if let Operand::Bytes(bytes) = item {
                    append_shown(text, &bytes)?;
                }
            }
        }
        "T*" => text.push('\n'),
        "BI" => return Err(PdfError::Unsupported("inline image")),
        _ => {}
    }
    stack.clear();
    Ok(())
}

fn append_shown(text: &mut String, bytes: &[u8]) -> Result<(), PdfError> {
    text.push_str(&decode_pdf_text(bytes)?);
    Ok(())
}

fn pop(stack: &mut Vec<Operand>) -> Result<Operand, PdfError> {
    stack.pop().ok_or(PdfError::Invalid("operand"))
}

fn pop_bytes(stack: &mut Vec<Operand>) -> Result<Vec<u8>, PdfError> {
    match pop(stack)? {
        Operand::Bytes(bytes) => Ok(bytes),
        Operand::Number | Operand::Array(_) => Err(PdfError::Invalid("operand")),
    }
}

fn read_array(bytes: &[u8], pos: &mut usize, depth: usize) -> Result<Operand, PdfError> {
    if depth > 8 {
        return Err(PdfError::Limit("array"));
    }
    if bytes.get(*pos) != Some(&b'[') {
        return Err(PdfError::Invalid("array"));
    }
    *pos += 1;
    let mut items = Vec::new();
    loop {
        skip_ws_comments(bytes, pos)?;
        let byte = *bytes.get(*pos).ok_or(PdfError::Truncated("array"))?;
        if byte == b']' {
            *pos += 1;
            break;
        }
        if items.len() >= 4096 {
            return Err(PdfError::Limit("array"));
        }
        if byte == b'(' {
            items.push(Operand::Bytes(read_literal(bytes, pos)?));
        } else if byte == b'<' {
            items.push(Operand::Bytes(read_hex(bytes, pos)?));
        } else if byte == b'[' {
            items.push(read_array(bytes, pos, depth + 1)?);
        } else if is_number_start(byte) {
            skip_number(bytes, pos)?;
            items.push(Operand::Number);
        } else {
            return Err(PdfError::Invalid("array"));
        }
    }
    Ok(Operand::Array(items))
}

fn read_word(bytes: &[u8], pos: &mut usize) -> Result<String, PdfError> {
    let start = *pos;
    while bytes.get(*pos).is_some_and(|byte| is_regular(*byte)) {
        *pos += 1;
        if *pos - start > 128 {
            return Err(PdfError::Limit("operator"));
        }
    }
    if *pos == start {
        return Err(PdfError::Invalid("content"));
    }
    let word = bytes.get(start..*pos).ok_or(PdfError::Invalid("content"))?;
    std::str::from_utf8(word)
        .map(str::to_owned)
        .map_err(|_| PdfError::Invalid("operator"))
}

fn skip_name(bytes: &[u8], pos: &mut usize) -> Result<(), PdfError> {
    if bytes.get(*pos) != Some(&b'/') {
        return Err(PdfError::Invalid("name"));
    }
    *pos += 1;
    let start = *pos;
    while bytes.get(*pos).is_some_and(|byte| is_regular(*byte)) {
        *pos += 1;
    }
    if *pos == start {
        return Err(PdfError::Invalid("name"));
    }
    Ok(())
}

fn skip_number(bytes: &[u8], pos: &mut usize) -> Result<(), PdfError> {
    if matches!(bytes.get(*pos), Some(b'+' | b'-')) {
        *pos += 1;
    }
    let start = *pos;
    consume_digits(bytes, pos);
    if bytes.get(*pos) == Some(&b'.') {
        *pos += 1;
        consume_digits(bytes, pos);
    }
    if matches!(bytes.get(*pos), Some(b'e' | b'E')) {
        *pos += 1;
        if matches!(bytes.get(*pos), Some(b'+' | b'-')) {
            *pos += 1;
        }
        let exponent = *pos;
        consume_digits(bytes, pos);
        if *pos == exponent {
            return Err(PdfError::Invalid("number"));
        }
    }
    if *pos == start {
        return Err(PdfError::Invalid("number"));
    }
    Ok(())
}

fn consume_digits(bytes: &[u8], pos: &mut usize) {
    while bytes.get(*pos).is_some_and(u8::is_ascii_digit) {
        *pos += 1;
    }
}

fn skip_ws_comments(bytes: &[u8], pos: &mut usize) -> Result<(), PdfError> {
    loop {
        let Some(byte) = bytes.get(*pos).copied() else {
            return Ok(());
        };
        if is_ws(byte) {
            *pos += 1;
            continue;
        }
        if byte == b'%' {
            *pos += 1;
            while let Some(next) = bytes.get(*pos).copied() {
                *pos += 1;
                if next == b'\n' || next == b'\r' {
                    break;
                }
            }
            continue;
        }
        return Ok(());
    }
}

fn is_number_start(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.')
}

fn is_regular(byte: u8) -> bool {
    !is_ws(byte)
        && !matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_escapes_hex_and_arrays() -> Result<(), PdfError> {
        assert_eq!(shown_text(b"(A\\nB) Tj")?, "A\nB");
        assert_eq!(shown_text(b"<4869> Tj")?, "Hi");
        assert_eq!(shown_text(b"[(Hello) -10 (World)] TJ")?, "HelloWorld");
        assert_eq!(shown_text(b"(Next) '")?, "\nNext");
        Ok(())
    }
}
