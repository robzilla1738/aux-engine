//! UTF-16 code-unit offsets into a Unicode scalar string.
//!
//! DOM boundary offsets are UTF-16 code units. Text in this DOM is a Rust
//! string, which cannot store a lone surrogate, so an offset that would split
//! a supplementary scalar is [`crate::DomError::IndexSize`] rather than a
//! fabricated unpaired surrogate.

use crate::DomError;

pub(crate) fn unit_len(text: &str) -> Result<u32, DomError> {
    let mut units = 0_u32;
    for character in text.chars() {
        let width = u32::try_from(character.len_utf16()).map_err(|_| DomError::IndexSize)?;
        units = units.checked_add(width).ok_or(DomError::IndexSize)?;
    }
    Ok(units)
}

pub(crate) fn byte_index(text: &str, offset: u32) -> Result<usize, DomError> {
    if offset == 0 {
        return Ok(0);
    }
    let mut units = 0_u32;
    for (index, character) in text.char_indices() {
        if units == offset {
            return Ok(index);
        }
        let width = u32::try_from(character.len_utf16()).map_err(|_| DomError::IndexSize)?;
        let next = units.checked_add(width).ok_or(DomError::IndexSize)?;
        if offset < next {
            return Err(DomError::IndexSize);
        }
        units = next;
    }
    if units == offset {
        return Ok(text.len());
    }
    Err(DomError::IndexSize)
}

pub(crate) fn slice(text: &str, start: u32, end: u32) -> Result<&str, DomError> {
    if start > end {
        return Err(DomError::IndexSize);
    }
    let from = byte_index(text, start)?;
    let to = byte_index(text, end)?;
    text.get(from..to).ok_or(DomError::IndexSize)
}
