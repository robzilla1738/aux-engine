//! Windows BMP and ICO DIB decoding to straight RGBA8.
//!
//! Spec: Microsoft Windows BMP file format (`BITMAPFILEHEADER`,
//! `BITMAPCOREHEADER`, `BITMAPINFOHEADER` and V3+ masks, `BI_RGB` and
//! `BI_BITFIELDS`); Microsoft ICO container format (directory entries, PNG and
//! DIB icon payloads, 1-bit AND transparency mask).

use crate::error::CodecError;
use crate::png::{Image, MAX_IMAGE_BYTES};

/// First two bytes of a BMP file.
pub(crate) const BMP_PREFIX: [u8; 2] = *b"BM";

const FILE_HEADER_BYTES: usize = 14;
const CORE_HEADER_BYTES: usize = 12;
const INFO_HEADER_BYTES: usize = 40;
const BITFIELDS_EXTRA_BYTES: usize = 12;

#[derive(Debug, Clone, Copy)]
struct Masks {
    red: u32,
    green: u32,
    blue: u32,
    alpha: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct Dib {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) top_down: bool,
    pub(crate) bit_count: u16,
    masks: Option<Masks>,
    palette: Vec<[u8; 3]>,
    pub(crate) pixel_offset: usize,
}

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

fn le_i32(bytes: &[u8], pos: usize) -> Result<i32, CodecError> {
    let end = pos.checked_add(4).ok_or(CodecError::Truncated)?;
    let raw: [u8; 4] = bytes
        .get(pos..end)
        .ok_or(CodecError::Truncated)?
        .try_into()
        .map_err(|_| CodecError::Truncated)?;
    Ok(i32::from_le_bytes(raw))
}

fn checked_dimension(value: usize) -> Result<u32, CodecError> {
    u32::try_from(value).map_err(|_| CodecError::OversizedImage)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_bmp_dib(input: &[u8], start: usize, icon: bool) -> Result<Dib, CodecError> {
    let header_size =
        usize::try_from(le_u32(input, start)?).map_err(|_| CodecError::OversizedImage)?;
    let header_end = start
        .checked_add(header_size)
        .ok_or(CodecError::Truncated)?;
    if header_end > input.len() {
        return Err(CodecError::Truncated);
    }
    let (width, height, bit_count, compression, top_down, palette_entry_bytes) =
        if header_size == CORE_HEADER_BYTES {
            let width = usize::from(le_u16(input, start + 4)?);
            let height = usize::from(le_u16(input, start + 6)?);
            let planes = le_u16(input, start + 8)?;
            let bit_count = le_u16(input, start + 10)?;
            if planes != 1 || width == 0 || height == 0 {
                return Err(CodecError::Invalid("bmp core header"));
            }
            (width, height, bit_count, 0_u32, false, 3_usize)
        } else if header_size >= INFO_HEADER_BYTES {
            let width_i = le_i32(input, start + 4)?;
            let height_i = le_i32(input, start + 8)?;
            if width_i <= 0 || height_i == 0 {
                return Err(CodecError::Invalid("bmp dimensions"));
            }
            let width = usize::try_from(width_i).map_err(|_| CodecError::OversizedImage)?;
            let absolute_height =
                usize::try_from(height_i.unsigned_abs()).map_err(|_| CodecError::OversizedImage)?;
            let top_down = height_i < 0;
            let height = if icon {
                if absolute_height < 2 || !absolute_height.is_multiple_of(2) {
                    return Err(CodecError::Invalid("ico dib height"));
                }
                absolute_height / 2
            } else {
                absolute_height
            };
            if width == 0 || height == 0 {
                return Err(CodecError::Invalid("bmp dimensions"));
            }
            let planes = le_u16(input, start + 12)?;
            if planes != 1 {
                return Err(CodecError::Invalid("bmp planes"));
            }
            let bit_count = le_u16(input, start + 14)?;
            if !matches!(bit_count, 1 | 4 | 8 | 24 | 32) {
                return Err(if bit_count == 16 {
                    CodecError::Unsupported("16-bit bmp")
                } else {
                    CodecError::Invalid("bmp bit depth")
                });
            }
            let compression = le_u32(input, start + 16)?;
            if compression != 0 && !(compression == 3 && bit_count == 32) {
                return Err(CodecError::Unsupported("bmp compression"));
            }
            (
                width,
                height,
                bit_count,
                compression,
                top_down && !icon,
                4_usize,
            )
        } else {
            return Err(CodecError::Unsupported("bmp header"));
        };

    if !matches!(bit_count, 1 | 4 | 8 | 24 | 32) {
        return Err(CodecError::Unsupported("bmp bit depth"));
    }
    let mut palette_start = header_end;
    let masks = if compression == 3 {
        if header_size >= 56 {
            Some(Masks {
                red: le_u32(input, start + 40)?,
                green: le_u32(input, start + 44)?,
                blue: le_u32(input, start + 48)?,
                alpha: le_u32(input, start + 52)?,
            })
        } else if header_size >= 52 {
            Some(Masks {
                red: le_u32(input, start + 40)?,
                green: le_u32(input, start + 44)?,
                blue: le_u32(input, start + 48)?,
                alpha: 0,
            })
        } else {
            palette_start = palette_start
                .checked_add(BITFIELDS_EXTRA_BYTES)
                .ok_or(CodecError::Truncated)?;
            if palette_start > input.len() {
                return Err(CodecError::Truncated);
            }
            Some(Masks {
                red: le_u32(input, start + 40)?,
                green: le_u32(input, start + 44)?,
                blue: le_u32(input, start + 48)?,
                alpha: 0,
            })
        }
    } else {
        None
    };
    if let Some(masks) = masks
        && (masks.red == 0 || masks.green == 0 || masks.blue == 0)
    {
        return Err(CodecError::Invalid("bmp masks"));
    }

    let palette_entries = if bit_count <= 8 {
        let maximum = 1_usize << bit_count;
        let declared = if header_size == CORE_HEADER_BYTES {
            0_usize
        } else {
            let used = usize::try_from(le_u32(input, start + 32)?)
                .map_err(|_| CodecError::Invalid("bmp palette"))?;
            if used == 0 { maximum } else { used }
        };
        if declared == 0 || declared > maximum || declared > 256 {
            return Err(CodecError::Invalid("bmp palette"));
        }
        declared
    } else {
        0
    };
    let palette_bytes = palette_entries
        .checked_mul(palette_entry_bytes)
        .ok_or(CodecError::OversizedImage)?;
    let mut palette = Vec::new();
    palette
        .try_reserve_exact(palette_entries)
        .map_err(|_| CodecError::OversizedImage)?;
    for index in 0..palette_entries {
        let offset = palette_start
            .checked_add(index * palette_entry_bytes)
            .ok_or(CodecError::Truncated)?;
        let blue = *input.get(offset).ok_or(CodecError::Truncated)?;
        let green = *input.get(offset + 1).ok_or(CodecError::Truncated)?;
        let red = *input.get(offset + 2).ok_or(CodecError::Truncated)?;
        palette.push([red, green, blue]);
    }
    let pixel_offset = palette_start
        .checked_add(palette_bytes)
        .ok_or(CodecError::Truncated)?;
    if pixel_offset > input.len() {
        return Err(CodecError::Truncated);
    }
    // Validate the frame size before any allocation.
    let _ = Image::checked_rgba_len(checked_dimension(width)?, checked_dimension(height)?)?;
    Ok(Dib {
        width,
        height,
        top_down,
        bit_count,
        masks,
        palette,
        pixel_offset,
    })
}

pub(crate) fn decode_bmp(input: &[u8]) -> Result<Image, CodecError> {
    if !input.starts_with(&BMP_PREFIX) {
        return Err(CodecError::UnknownFormat);
    }
    if input.len() < FILE_HEADER_BYTES {
        return Err(CodecError::Truncated);
    }
    let pixel_offset =
        usize::try_from(le_u32(input, 10)?).map_err(|_| CodecError::OversizedImage)?;
    let dib = decode_bmp_dib(input, FILE_HEADER_BYTES, false)?;
    if pixel_offset < dib.pixel_offset {
        return Err(CodecError::Invalid("bmp pixel offset"));
    }
    let pixels = input.get(pixel_offset..).ok_or(CodecError::Truncated)?;
    let (image, _) = decode_dib_pixels(&dib, pixels, false)?;
    Ok(image)
}

pub(crate) fn decode_dib_pixels(
    dib: &Dib,
    pixels: &[u8],
    keep_32_alpha: bool,
) -> Result<(Image, usize), CodecError> {
    let width = dib.width;
    let height = dib.height;
    let bits = usize::from(dib.bit_count);
    let stride_bits = width.checked_mul(bits).ok_or(CodecError::OversizedImage)?;
    let stride = stride_bits
        .checked_add(31)
        .ok_or(CodecError::OversizedImage)?
        / 32
        * 4;
    let required = stride
        .checked_mul(height)
        .ok_or(CodecError::OversizedImage)?;
    if pixels.len() < required {
        return Err(CodecError::Truncated);
    }
    if required > MAX_IMAGE_BYTES {
        return Err(CodecError::OversizedImage);
    }
    let width_u32 = checked_dimension(width)?;
    let height_u32 = checked_dimension(height)?;
    let rgba_len = Image::checked_rgba_len(width_u32, height_u32)?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    rgba.resize(rgba_len, 0);
    for row in 0..height {
        let row_start = row.checked_mul(stride).ok_or(CodecError::Truncated)?;
        let row_end = row_start.checked_add(stride).ok_or(CodecError::Truncated)?;
        let row_data = pixels
            .get(row_start..row_end)
            .ok_or(CodecError::Truncated)?;
        let y = if dib.top_down { row } else { height - 1 - row };
        for x in 0..width {
            let pixel = match dib.bit_count {
                1 | 4 | 8 => {
                    let bit = x.checked_mul(bits).ok_or(CodecError::Invalid("bmp"))?;
                    let byte = *row_data.get(bit / 8).ok_or(CodecError::Truncated)?;
                    let shift = 8 - bits - bit % 8;
                    let mask = u8::try_from((1_u16 << bits) - 1)
                        .map_err(|_| CodecError::Invalid("bmp"))?;
                    let index = usize::from((byte >> shift) & mask);
                    let rgb = dib
                        .palette
                        .get(index)
                        .ok_or(CodecError::Invalid("bmp palette index"))?;
                    [rgb[0], rgb[1], rgb[2], 255]
                }
                24 => {
                    let offset = x.checked_mul(3).ok_or(CodecError::Truncated)?;
                    let blue = *row_data.get(offset).ok_or(CodecError::Truncated)?;
                    let green = *row_data.get(offset + 1).ok_or(CodecError::Truncated)?;
                    let red = *row_data.get(offset + 2).ok_or(CodecError::Truncated)?;
                    [red, green, blue, 255]
                }
                32 => {
                    let offset = x.checked_mul(4).ok_or(CodecError::Truncated)?;
                    let blue = *row_data.get(offset).ok_or(CodecError::Truncated)?;
                    let green = *row_data.get(offset + 1).ok_or(CodecError::Truncated)?;
                    let red = *row_data.get(offset + 2).ok_or(CodecError::Truncated)?;
                    let alpha = *row_data.get(offset + 3).ok_or(CodecError::Truncated)?;
                    if let Some(masks) = dib.masks {
                        let raw = u32::from_le_bytes([blue, green, red, alpha]);
                        [
                            extract_channel(raw, masks.red),
                            extract_channel(raw, masks.green),
                            extract_channel(raw, masks.blue),
                            if masks.alpha == 0 {
                                255
                            } else {
                                extract_channel(raw, masks.alpha)
                            },
                        ]
                    } else if keep_32_alpha {
                        [red, green, blue, alpha]
                    } else {
                        [red, green, blue, 255]
                    }
                }
                _ => return Err(CodecError::Unsupported("bmp bit depth")),
            };
            let target = (y * width + x)
                .checked_mul(4)
                .ok_or(CodecError::OversizedImage)?;
            let slot = rgba
                .get_mut(target..target + 4)
                .ok_or(CodecError::OversizedImage)?;
            slot.copy_from_slice(&pixel);
        }
    }
    Ok((Image::from_rgba(width_u32, height_u32, rgba)?, required))
}

fn extract_channel(raw: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let maximum = u64::from(mask >> shift);
    let value = u64::from((raw & mask) >> shift);
    let scaled = (value * 255 + maximum / 2) / maximum;
    u8::try_from(scaled).unwrap_or(255)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp_24(width: u32, height: u32, top_down: bool, pixels: &[[u8; 3]]) -> Vec<u8> {
        let width_usize = usize::try_from(width).unwrap_or(0);
        let height_usize = usize::try_from(height).unwrap_or(0);
        let stride = (width_usize * 3).div_ceil(4) * 4;
        let mut file = Vec::new();
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&0_u32.to_le_bytes());
        file.extend_from_slice(&0_u32.to_le_bytes());
        let pixel_offset = 14 + 40;
        file.extend_from_slice(&u32::try_from(pixel_offset).unwrap_or(0).to_le_bytes());
        file.extend_from_slice(&40_u32.to_le_bytes());
        let signed_height = if top_down {
            -i32::try_from(height).unwrap_or(i32::MAX)
        } else {
            i32::try_from(height).unwrap_or(i32::MAX)
        };
        file.extend_from_slice(&i32::try_from(width).unwrap_or(i32::MAX).to_le_bytes());
        file.extend_from_slice(&signed_height.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&24_u16.to_le_bytes());
        file.extend_from_slice(&0_u32.to_le_bytes());
        let image_size = stride * height_usize;
        file.extend_from_slice(&u32::try_from(image_size).unwrap_or(0).to_le_bytes());
        file.extend_from_slice(&[0; 16]);
        for row in 0..height_usize {
            let source_row = if top_down {
                row
            } else {
                height_usize - 1 - row
            };
            let mut row_bytes = Vec::with_capacity(stride);
            for x in 0..width_usize {
                let [red, green, blue] = pixels[source_row * width_usize + x];
                row_bytes.extend_from_slice(&[blue, green, red]);
            }
            while row_bytes.len() < stride {
                row_bytes.push(0);
            }
            file.extend_from_slice(&row_bytes);
        }
        file
    }

    #[test]
    fn decodes_bottom_up_and_top_down_24_bit_bmp() -> Result<(), CodecError> {
        let pixels = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
        let bottom = decode_bmp(&bmp_24(2, 2, false, &pixels))?;
        assert_eq!((bottom.width(), bottom.height()), (2, 2));
        assert_eq!(
            bottom.rgba(),
            [
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255
            ]
        );

        let top = decode_bmp(&bmp_24(2, 2, true, &pixels))?;
        assert_eq!(
            top.rgba(),
            [
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255
            ]
        );
        Ok(())
    }

    #[test]
    fn decodes_8_bit_palette_and_32_bit_bitfields() -> Result<(), CodecError> {
        // 2x1 8-bit palette: red then green (indices 1 and 2).
        let mut file = Vec::new();
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&0_u32.to_le_bytes());
        file.extend_from_slice(&0_u32.to_le_bytes());
        let palette_offset = 14 + 40;
        let pixel_offset = palette_offset + 4 * 4;
        #[allow(clippy::cast_possible_truncation)]
        file.extend_from_slice(&u32::try_from(pixel_offset).unwrap_or(0).to_le_bytes());
        file.extend_from_slice(&40_u32.to_le_bytes());
        file.extend_from_slice(&2_i32.to_le_bytes());
        file.extend_from_slice(&1_i32.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&8_u16.to_le_bytes());
        file.extend_from_slice(&0_u32.to_le_bytes());
        file.extend_from_slice(&8_u32.to_le_bytes());
        file.extend_from_slice(&[0; 8]); // xppm, yppm
        file.extend_from_slice(&4_u32.to_le_bytes()); // clrUsed
        file.extend_from_slice(&0_u32.to_le_bytes()); // clrImportant
        file.extend_from_slice(&[0, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 255, 0]);
        file.extend_from_slice(&[1, 2, 0, 0]);
        let image = decode_bmp(&file)?;
        assert_eq!(image.rgba(), [255, 0, 0, 255, 0, 255, 0, 255]);

        // 1x1 32-bit BI_BITFIELDS with RGBA masks in the extended header.
        let mut masked = Vec::new();
        masked.extend_from_slice(b"BM");
        masked.extend_from_slice(&0_u32.to_le_bytes());
        masked.extend_from_slice(&0_u32.to_le_bytes());
        let pixel_offset = 14 + 40 + 12;
        #[allow(clippy::cast_possible_truncation)]
        masked.extend_from_slice(&u32::try_from(pixel_offset).unwrap_or(0).to_le_bytes());
        masked.extend_from_slice(&40_u32.to_le_bytes());
        masked.extend_from_slice(&1_i32.to_le_bytes());
        masked.extend_from_slice(&1_i32.to_le_bytes());
        masked.extend_from_slice(&1_u16.to_le_bytes());
        masked.extend_from_slice(&32_u16.to_le_bytes());
        masked.extend_from_slice(&3_u32.to_le_bytes());
        masked.extend_from_slice(&4_u32.to_le_bytes());
        masked.extend_from_slice(&[0; 16]);
        masked.extend_from_slice(&0x00FF_0000_u32.to_le_bytes());
        masked.extend_from_slice(&0x0000_FF00_u32.to_le_bytes());
        masked.extend_from_slice(&0x0000_00FF_u32.to_le_bytes());
        masked.extend_from_slice(&[0x33, 0x22, 0x11, 0xA0]);
        let image = decode_bmp(&masked)?;
        assert_eq!(image.rgba(), [0x11, 0x22, 0x33, 255]);
        Ok(())
    }
}
