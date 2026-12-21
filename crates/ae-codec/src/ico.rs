//! Windows ICO/CUR icon container to straight RGBA8.
//!
//! Spec: Microsoft ICO file format (ICONDIR, ICONDIRENTRY, PNG or DIB image
//! payloads, and the 1-bit AND mask for DIB payloads). The largest directory
//! entry by width × height (then bit depth) is decoded.

use crate::bmp::{decode_bmp_dib, decode_dib_pixels};
use crate::error::CodecError;
use crate::png::{Image, SIGNATURE as PNG_SIGNATURE, decode_png};

const DIRECTORY_BYTES: usize = 6;
const ENTRY_BYTES: usize = 16;
const MAX_ICON_ENTRIES: usize = 1024;

fn le_u16(bytes: &[u8], pos: usize) -> Result<u16, CodecError> {
    let end = pos.checked_add(2).ok_or(CodecError::Truncated)?;
    let raw: [u8; 2] = bytes
        .get(pos..end)
        .ok_or(CodecError::Truncated)?
        .try_into()
        .map_err(|_| CodecError::Truncated)?;
    Ok(u16::from_le_bytes(raw))
}

fn le_u32(bytes: &[u8], pos: usize) -> Result<u32, CodecError> {
    let end = pos.checked_add(4).ok_or(CodecError::Truncated)?;
    let raw: [u8; 4] = bytes
        .get(pos..end)
        .ok_or(CodecError::Truncated)?
        .try_into()
        .map_err(|_| CodecError::Truncated)?;
    Ok(u32::from_le_bytes(raw))
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    width: u32,
    height: u32,
    bit_count: u16,
    size: usize,
    offset: usize,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_ico(input: &[u8]) -> Result<Image, CodecError> {
    if input.len() < DIRECTORY_BYTES {
        return Err(CodecError::Truncated);
    }
    let reserved = le_u16(input, 0)?;
    let kind = le_u16(input, 2)?;
    if reserved != 0 || !matches!(kind, 1 | 2) {
        return Err(CodecError::Invalid("ico header"));
    }
    let count = usize::from(le_u16(input, 4)?);
    if count == 0 || count > MAX_ICON_ENTRIES {
        return Err(CodecError::Invalid("ico count"));
    }
    let directory_end = count
        .checked_mul(ENTRY_BYTES)
        .and_then(|bytes| bytes.checked_add(DIRECTORY_BYTES))
        .ok_or(CodecError::Truncated)?;
    if directory_end > input.len() {
        return Err(CodecError::Truncated);
    }
    let mut best: Option<Entry> = None;
    for index in 0..count {
        let base = DIRECTORY_BYTES + index * ENTRY_BYTES;
        let width = match *input.get(base).ok_or(CodecError::Truncated)? {
            0 => 256_u32,
            value => u32::from(value),
        };
        let height = match *input.get(base + 1).ok_or(CodecError::Truncated)? {
            0 => 256_u32,
            value => u32::from(value),
        };
        let bit_count = le_u16(input, base + 6)?;
        let size = usize::try_from(le_u32(input, base + 8)?).map_err(|_| CodecError::Truncated)?;
        let offset =
            usize::try_from(le_u32(input, base + 12)?).map_err(|_| CodecError::Truncated)?;
        let end = offset.checked_add(size).ok_or(CodecError::Truncated)?;
        if size == 0 || end > input.len() {
            return Err(CodecError::Truncated);
        }
        let candidate = Entry {
            width,
            height,
            bit_count,
            size,
            offset,
        };
        let replace = match best {
            None => true,
            Some(current) => {
                let candidate_area = u64::from(candidate.width) * u64::from(candidate.height);
                let current_area = u64::from(current.width) * u64::from(current.height);
                (candidate_area, candidate.bit_count, candidate.size)
                    > (current_area, current.bit_count, current.size)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    let entry = best.ok_or(CodecError::Invalid("ico entries"))?;
    let payload_end = entry
        .offset
        .checked_add(entry.size)
        .ok_or(CodecError::Truncated)?;
    let payload = input
        .get(entry.offset..payload_end)
        .ok_or(CodecError::Truncated)?;
    if payload.starts_with(&PNG_SIGNATURE) {
        return decode_png(payload);
    }
    let dib = decode_bmp_dib(payload, 0, true)?;
    let pixels = payload
        .get(dib.pixel_offset..)
        .ok_or(CodecError::Truncated)?;
    let (mut image, consumed) = decode_dib_pixels(&dib, pixels, true)?;
    let alpha_used = dib.bit_count == 32
        && image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] != 0);
    let mask_data = pixels.get(consumed..);
    if !alpha_used {
        if let Some(mask) = mask_data {
            let mask_bytes = mask;
            if apply_and_mask(&mut image, dib.width, dib.height, dib.top_down, mask_bytes) {
                return Ok(image);
            }
            if dib.bit_count == 32 {
                for pixel in image.rgba_mut().as_chunks_mut::<4>().0 {
                    if pixel[3] == 0 {
                        pixel[3] = 255;
                    }
                }
            }
        } else if dib.bit_count == 32 {
            for pixel in image.rgba_mut().as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
    }
    Ok(image)
}

/// Applies the 1-bit AND mask (1 = transparent). Returns false when the mask
/// is absent or shorter than the stride requires.
fn apply_and_mask(
    image: &mut Image,
    width: usize,
    height: usize,
    top_down: bool,
    mask: &[u8],
) -> bool {
    let stride = width.div_ceil(32).saturating_mul(4);
    let Some(required) = stride.checked_mul(height) else {
        return false;
    };
    if mask.len() < required {
        return false;
    }
    let rgba = image.rgba_mut();
    for row in 0..height {
        let y = if top_down { row } else { height - 1 - row };
        for x in 0..width {
            let byte_offsets = row * stride + x / 8;
            let Some(byte) = mask.get(byte_offsets) else {
                return false;
            };
            if byte & (0x80 >> (x % 8)) != 0 {
                let offset = (y * width + x) * 4;
                if let Some(pixel) = rgba.get_mut(offset..offset + 4) {
                    pixel[3] = 0;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png() -> Result<Vec<u8>, CodecError> {
        let hex = "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c48900000010494441547801010500faff00112233ff02140166b9e1fac10000000049454e44ae426082";
        let bytes = hex.as_bytes();
        let mut out = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes.as_chunks::<2>().0 {
            let pair = std::str::from_utf8(pair).map_err(|_| CodecError::Invalid("hex"))?;
            let value = u8::from_str_radix(pair, 16).map_err(|_| CodecError::Invalid("hex"))?;
            out.push(value);
        }
        Ok(out)
    }

    #[test]
    fn decodes_png_payload_and_prefers_largest_entry() -> Result<(), CodecError> {
        let png = tiny_png()?;
        let mut file = Vec::new();
        file.extend_from_slice(&0_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&2_u16.to_le_bytes());
        let offset_small = 6 + 2 * 16;
        file.extend_from_slice(&[1, 1, 0, 0, 1, 0, 32, 0]);
        file.extend_from_slice(&1_u32.to_le_bytes());
        file.extend_from_slice(&u32::try_from(offset_small).unwrap_or(0).to_le_bytes());
        let offset_big = offset_small + 1;
        file.extend_from_slice(&[1, 1, 0, 0, 1, 0, 32, 0]);
        #[allow(clippy::cast_possible_truncation)]
        file.extend_from_slice(&(png.len() as u32).to_le_bytes());
        #[allow(clippy::cast_possible_truncation)]
        file.extend_from_slice(&u32::try_from(offset_big).unwrap_or(0).to_le_bytes());
        file.push(0);
        file.extend_from_slice(&png);
        // Second entry has the same dimensions but bigger payload; make its
        // declared size match the PNG and decode it.
        let image = decode_ico(&file)?;
        assert_eq!((image.width(), image.height()), (1, 1));
        assert_eq!(image.rgba(), [0x11, 0x22, 0x33, 0xFF]);
        Ok(())
    }

    #[test]
    fn decodes_32_bit_dib_icon_with_alpha_and_mask() -> Result<(), CodecError> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40_u32.to_le_bytes());
        dib.extend_from_slice(&2_i32.to_le_bytes());
        dib.extend_from_slice(&2_i32.to_le_bytes()); // 2x1 doubled height
        dib.extend_from_slice(&1_u16.to_le_bytes());
        dib.extend_from_slice(&32_u16.to_le_bytes());
        dib.extend_from_slice(&0_u32.to_le_bytes());
        dib.extend_from_slice(&8_u32.to_le_bytes());
        dib.extend_from_slice(&[0; 16]);
        // Bottom-up row: BGRA pixels with alpha 0 for first, 128 for second.
        dib.extend_from_slice(&[0, 0, 255, 0, 0, 255, 0, 128]);
        // AND mask row (1 = transparent).
        dib.extend_from_slice(&[0b0100_0000, 0, 0, 0]);
        let mut file = Vec::new();
        file.extend_from_slice(&0_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&[2, 1, 0, 0, 1, 0, 32, 0]);
        #[allow(clippy::cast_possible_truncation)]
        file.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        file.extend_from_slice(&(22_u32).to_le_bytes());
        file.extend_from_slice(&dib);
        let image = decode_ico(&file)?;
        assert_eq!((image.width(), image.height()), (2, 1));
        // Alpha is present on the second pixel, so the alpha channel wins over
        // the AND mask.
        assert_eq!(image.rgba(), [255, 0, 0, 0, 0, 255, 0, 128]);
        Ok(())
    }

    #[test]
    fn decodes_24_bit_dib_icon_with_and_mask() -> Result<(), CodecError> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40_u32.to_le_bytes());
        dib.extend_from_slice(&2_i32.to_le_bytes());
        dib.extend_from_slice(&2_i32.to_le_bytes());
        dib.extend_from_slice(&1_u16.to_le_bytes());
        dib.extend_from_slice(&24_u16.to_le_bytes());
        dib.extend_from_slice(&0_u32.to_le_bytes());
        dib.extend_from_slice(&8_u32.to_le_bytes());
        dib.extend_from_slice(&[0; 16]);
        dib.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        dib.extend_from_slice(&[0b1000_0000, 0, 0, 0]);
        let mut file = Vec::new();
        file.extend_from_slice(&0_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&[2, 1, 0, 0, 1, 0, 24, 0]);
        #[allow(clippy::cast_possible_truncation)]
        file.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        file.extend_from_slice(&(22_u32).to_le_bytes());
        file.extend_from_slice(&dib);
        let image = decode_ico(&file)?;
        assert_eq!(image.rgba(), [255, 0, 0, 0, 0, 255, 0, 255]);
        Ok(())
    }
}
