//! Non-interlaced 8-bit PNG to straight RGBA8.
//!
//! Spec: PNG Specification (Second Edition) §5 (chunks) and §9 (filtering).

use crate::error::CodecError;
use crate::inflate::inflate_zlib;

/// Largest accepted `Length` field on one PNG chunk.
pub const MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;

/// Largest accepted decoded RGBA image, in bytes.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Decoded 8-bit image in non-premultiplied RGBA byte order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Straight RGBA8 pixels, row-major, four bytes per pixel.
    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

struct Header {
    width: usize,
    height: usize,
    color: u8,
}

struct DecodedChunks {
    header: Header,
    palette: Option<Vec<u8>>,
    trns: Option<Vec<u8>>,
    idat: Vec<u8>,
}

/// Decodes a PNG file into RGBA8.
///
/// Interlaced images and bit depths other than 8 are rejected. Ancillary chunks
/// other than `tRNS` are ignored after their CRC is checked. Critical chunks
/// this decoder does not know are rejected.
///
/// # Errors
/// Returns [`CodecError::Truncated`] when a chunk is cut off, [`CodecError::OversizedChunk`]
/// when a chunk length exceeds [`MAX_CHUNK_BYTES`], and [`CodecError::OversizedImage`]
/// when the decoded image would exceed [`MAX_IMAGE_BYTES`].
pub fn decode_png(input: &[u8]) -> Result<Image, CodecError> {
    let signature = input.get(..SIGNATURE.len()).ok_or(CodecError::Truncated)?;
    if signature != SIGNATURE {
        return Err(CodecError::Invalid("signature"));
    }
    let chunks = read_chunks(&input[SIGNATURE.len()..])?;
    let samples = decode_samples(&chunks)?;
    expand_rgba(&chunks, &samples)
}

fn read_chunks(input: &[u8]) -> Result<DecodedChunks, CodecError> {
    let mut pos = 0_usize;
    let mut header = None;
    let mut palette = None;
    let mut trns = None;
    let mut idat = Vec::new();
    let mut idat_closed = false;
    let mut saw_iend = false;
    while pos < input.len() {
        if saw_iend {
            return Err(CodecError::Invalid("trailing bytes"));
        }
        let length = read_u32(input, pos)?;
        let length_usize = usize::try_from(length).map_err(|_| CodecError::OversizedChunk)?;
        if length_usize > MAX_CHUNK_BYTES {
            return Err(CodecError::OversizedChunk);
        }
        let data_at = pos.checked_add(8).ok_or(CodecError::Truncated)?;
        let data_end = data_at
            .checked_add(length_usize)
            .ok_or(CodecError::Truncated)?;
        let crc_end = data_end.checked_add(4).ok_or(CodecError::Truncated)?;
        if crc_end > input.len() {
            return Err(CodecError::Truncated);
        }
        let kind = input.get(pos + 4..data_at).ok_or(CodecError::Truncated)?;
        let data = input.get(data_at..data_end).ok_or(CodecError::Truncated)?;
        let stored = read_u32(input, data_end)?;
        if png_crc(kind, data) != stored {
            return Err(CodecError::BadChecksum);
        }
        let kind = kind_array(kind)?;
        match &kind {
            b"IHDR" => {
                if header.is_some() || pos != 0 {
                    return Err(CodecError::Invalid("IHDR"));
                }
                header = Some(read_header(data)?);
            }
            b"PLTE" => {
                if header.is_none() || palette.is_some() || !idat.is_empty() {
                    return Err(CodecError::Invalid("PLTE"));
                }
                palette = Some(read_palette(data, header.as_ref())?);
            }
            b"tRNS" => {
                if header.is_none() || trns.is_some() || !idat.is_empty() {
                    return Err(CodecError::Invalid("tRNS"));
                }
                trns = Some(read_trns(data, header.as_ref(), palette.as_deref())?);
            }
            b"IDAT" => {
                if header.is_none() || idat_closed {
                    return Err(CodecError::Invalid("IDAT"));
                }
                if idat
                    .len()
                    .checked_add(data.len())
                    .ok_or(CodecError::OversizedChunk)?
                    > MAX_IMAGE_BYTES
                {
                    return Err(CodecError::OversizedChunk);
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                if header.is_none() || idat.is_empty() || !data.is_empty() {
                    return Err(CodecError::Invalid("IEND"));
                }
                idat_closed = true;
                saw_iend = true;
            }
            _ => {
                if idat_closed {
                    return Err(CodecError::Invalid("chunk after IEND"));
                }
                if !idat.is_empty() {
                    idat_closed = true;
                }
                if kind[0].is_ascii_uppercase() {
                    return Err(CodecError::Unsupported("critical chunk"));
                }
            }
        }
        pos = crc_end;
    }
    if !saw_iend {
        return Err(CodecError::Truncated);
    }
    Ok(DecodedChunks {
        header: header.ok_or(CodecError::Invalid("IHDR"))?,
        palette,
        trns,
        idat,
    })
}

fn kind_array(kind: &[u8]) -> Result<[u8; 4], CodecError> {
    let mut array = [0_u8; 4];
    let bytes = kind.get(..4).ok_or(CodecError::Truncated)?;
    array.copy_from_slice(bytes);
    Ok(array)
}

fn read_u32(input: &[u8], pos: usize) -> Result<u32, CodecError> {
    let end = pos.checked_add(4).ok_or(CodecError::Truncated)?;
    let mut bytes = [0_u8; 4];
    bytes.copy_from_slice(input.get(pos..end).ok_or(CodecError::Truncated)?);
    Ok(u32::from_be_bytes(bytes))
}

fn png_crc(kind: &[u8], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in kind.iter().chain(data) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn read_header(data: &[u8]) -> Result<Header, CodecError> {
    if data.len() != 13 {
        return Err(CodecError::Invalid("IHDR"));
    }
    let width = usize::try_from(read_u32(data, 0)?).map_err(|_| CodecError::OversizedImage)?;
    let height = usize::try_from(read_u32(data, 4)?).map_err(|_| CodecError::OversizedImage)?;
    if width == 0 || height == 0 {
        return Err(CodecError::Invalid("dimensions"));
    }
    let bit_depth = *data.get(8).ok_or(CodecError::Invalid("IHDR"))?;
    let color = *data.get(9).ok_or(CodecError::Invalid("IHDR"))?;
    let compression = *data.get(10).ok_or(CodecError::Invalid("IHDR"))?;
    let filter = *data.get(11).ok_or(CodecError::Invalid("IHDR"))?;
    let interlace = *data.get(12).ok_or(CodecError::Invalid("IHDR"))?;
    if bit_depth != 8 {
        return Err(CodecError::Unsupported("bit depth"));
    }
    if !matches!(color, 0 | 2 | 3 | 4 | 6) {
        return Err(CodecError::Invalid("color type"));
    }
    if compression != 0 {
        return Err(CodecError::Unsupported("compression method"));
    }
    if filter != 0 {
        return Err(CodecError::Unsupported("filter method"));
    }
    if interlace != 0 {
        return Err(CodecError::Unsupported("interlace"));
    }
    let pixels = width
        .checked_mul(height)
        .ok_or(CodecError::OversizedImage)?;
    let rgba_bytes = pixels.checked_mul(4).ok_or(CodecError::OversizedImage)?;
    if rgba_bytes > MAX_IMAGE_BYTES {
        return Err(CodecError::OversizedImage);
    }
    Ok(Header {
        width,
        height,
        color,
    })
}

fn read_palette(data: &[u8], header: Option<&Header>) -> Result<Vec<u8>, CodecError> {
    let header = header.ok_or(CodecError::Invalid("PLTE"))?;
    if matches!(header.color, 0 | 4)
        || data.is_empty()
        || data.len() > 256 * 3
        || !data.len().is_multiple_of(3)
    {
        return Err(CodecError::Invalid("PLTE"));
    }
    Ok(data.to_vec())
}

fn read_trns(
    data: &[u8],
    header: Option<&Header>,
    palette: Option<&[u8]>,
) -> Result<Vec<u8>, CodecError> {
    let header = header.ok_or(CodecError::Invalid("tRNS"))?;
    let valid = match header.color {
        0 => data.len() == 2,
        2 => data.len() == 6,
        3 => palette.is_some_and(|colors| !data.is_empty() && data.len() <= colors.len() / 3),
        _ => false,
    };
    if !valid {
        return Err(CodecError::Invalid("tRNS"));
    }
    Ok(data.to_vec())
}

fn bytes_per_pixel(color: u8) -> Result<usize, CodecError> {
    match color {
        0 | 3 => Ok(1),
        2 => Ok(3),
        4 => Ok(2),
        6 => Ok(4),
        _ => Err(CodecError::Invalid("color type")),
    }
}

fn decode_samples(chunks: &DecodedChunks) -> Result<Vec<u8>, CodecError> {
    let bpp = bytes_per_pixel(chunks.header.color)?;
    let stride = chunks
        .header
        .width
        .checked_mul(bpp)
        .ok_or(CodecError::OversizedImage)?;
    let row = stride.checked_add(1).ok_or(CodecError::OversizedImage)?;
    let expected = row
        .checked_mul(chunks.header.height)
        .ok_or(CodecError::OversizedImage)?;
    if expected > MAX_IMAGE_BYTES {
        return Err(CodecError::OversizedImage);
    }
    let raw = inflate_zlib(&chunks.idat, expected)?;
    if raw.len() != expected {
        return Err(CodecError::Invalid("image data length"));
    }
    unfilter(&raw, chunks.header.height, stride, bpp)
}

fn unfilter(raw: &[u8], height: usize, stride: usize, bpp: usize) -> Result<Vec<u8>, CodecError> {
    let out_len = stride
        .checked_mul(height)
        .ok_or(CodecError::OversizedImage)?;
    let mut out = vec![0_u8; out_len];
    let mut raw_pos = 0_usize;
    for row in 0..height {
        let filter = *raw.get(raw_pos).ok_or(CodecError::Truncated)?;
        raw_pos += 1;
        for col in 0..stride {
            let sample = *raw.get(raw_pos).ok_or(CodecError::Truncated)?;
            raw_pos += 1;
            let left = if col >= bpp {
                *out.get(row * stride + col - bpp)
                    .ok_or(CodecError::Invalid("filter"))?
            } else {
                0
            };
            let up = if row > 0 {
                *out.get((row - 1) * stride + col)
                    .ok_or(CodecError::Invalid("filter"))?
            } else {
                0
            };
            let up_left = if row > 0 && col >= bpp {
                *out.get((row - 1) * stride + col - bpp)
                    .ok_or(CodecError::Invalid("filter"))?
            } else {
                0
            };
            let predicted = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => average(left, up)?,
                4 => paeth(left, up, up_left),
                _ => return Err(CodecError::Invalid("filter")),
            };
            let slot = out
                .get_mut(row * stride + col)
                .ok_or(CodecError::Invalid("filter"))?;
            *slot = sample.wrapping_add(predicted);
        }
    }
    Ok(out)
}

fn average(left: u8, up: u8) -> Result<u8, CodecError> {
    let sum = u16::from(left) + u16::from(up);
    u8::try_from(sum / 2).map_err(|_| CodecError::Invalid("filter"))
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let a = i16::from(left);
    let b = i16::from(up);
    let c = i16::from(up_left);
    let estimate = i32::from(a) + i32::from(b) - i32::from(c);
    let dist_left = (estimate - i32::from(a)).abs();
    let dist_up = (estimate - i32::from(b)).abs();
    let dist_up_left = (estimate - i32::from(c)).abs();
    if dist_left <= dist_up && dist_left <= dist_up_left {
        left
    } else if dist_up <= dist_up_left {
        up
    } else {
        up_left
    }
}

fn expand_rgba(chunks: &DecodedChunks, samples: &[u8]) -> Result<Image, CodecError> {
    let pixel_count = chunks
        .header
        .width
        .checked_mul(chunks.header.height)
        .ok_or(CodecError::OversizedImage)?;
    let mut rgba = Vec::new();
    rgba.try_reserve(
        pixel_count
            .checked_mul(4)
            .ok_or(CodecError::OversizedImage)?,
    )
    .map_err(|_| CodecError::OversizedImage)?;
    match chunks.header.color {
        0 => expand_gray(samples, chunks.trns.as_deref(), &mut rgba)?,
        2 => expand_rgb(samples, chunks.trns.as_deref(), &mut rgba)?,
        3 => expand_indexed(samples, chunks, &mut rgba)?,
        4 => expand_gray_alpha(samples, &mut rgba)?,
        6 => rgba.extend_from_slice(samples),
        _ => return Err(CodecError::Invalid("color type")),
    }
    let rgba_len = pixel_count
        .checked_mul(4)
        .ok_or(CodecError::OversizedImage)?;
    if rgba.len() != rgba_len {
        return Err(CodecError::Invalid("image data length"));
    }
    Ok(Image {
        width: u32::try_from(chunks.header.width).map_err(|_| CodecError::OversizedImage)?,
        height: u32::try_from(chunks.header.height).map_err(|_| CodecError::OversizedImage)?,
        rgba,
    })
}

fn expand_gray(samples: &[u8], trns: Option<&[u8]>, rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    let key = match trns {
        Some(bytes) => Some(read_u16(bytes)?),
        None => None,
    };
    for &sample in samples {
        let alpha = if key == Some(u16::from(sample)) {
            0
        } else {
            255
        };
        rgba.extend_from_slice(&[sample, sample, sample, alpha]);
    }
    Ok(())
}

fn expand_rgb(samples: &[u8], trns: Option<&[u8]>, rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    let key = match trns {
        Some(bytes) => {
            if bytes.len() != 6 {
                return Err(CodecError::Invalid("tRNS"));
            }
            Some((
                read_u16(bytes)?,
                read_u16(&bytes[2..])?,
                read_u16(&bytes[4..])?,
            ))
        }
        None => None,
    };
    let mut index = 0_usize;
    while index + 2 < samples.len() {
        let red = *samples.get(index).ok_or(CodecError::Invalid("samples"))?;
        let green = *samples
            .get(index + 1)
            .ok_or(CodecError::Invalid("samples"))?;
        let blue = *samples
            .get(index + 2)
            .ok_or(CodecError::Invalid("samples"))?;
        let alpha = if key == Some((u16::from(red), u16::from(green), u16::from(blue))) {
            0
        } else {
            255
        };
        rgba.extend_from_slice(&[red, green, blue, alpha]);
        index += 3;
    }
    if index != samples.len() {
        return Err(CodecError::Invalid("samples"));
    }
    Ok(())
}

fn expand_gray_alpha(samples: &[u8], rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    if !samples.len().is_multiple_of(2) {
        return Err(CodecError::Invalid("samples"));
    }
    let mut index = 0_usize;
    while index < samples.len() {
        let gray = *samples.get(index).ok_or(CodecError::Invalid("samples"))?;
        let alpha = *samples
            .get(index + 1)
            .ok_or(CodecError::Invalid("samples"))?;
        rgba.extend_from_slice(&[gray, gray, gray, alpha]);
        index += 2;
    }
    Ok(())
}

fn expand_indexed(
    samples: &[u8],
    chunks: &DecodedChunks,
    rgba: &mut Vec<u8>,
) -> Result<(), CodecError> {
    let palette = chunks
        .palette
        .as_deref()
        .ok_or(CodecError::Invalid("PLTE"))?;
    let entries = palette.len() / 3;
    for &index in samples {
        let entry = usize::from(index);
        if entry >= entries {
            return Err(CodecError::Invalid("palette index"));
        }
        let at = entry * 3;
        let red = *palette.get(at).ok_or(CodecError::Invalid("PLTE"))?;
        let green = *palette.get(at + 1).ok_or(CodecError::Invalid("PLTE"))?;
        let blue = *palette.get(at + 2).ok_or(CodecError::Invalid("PLTE"))?;
        let alpha = chunks
            .trns
            .as_deref()
            .and_then(|alphas| alphas.get(entry).copied())
            .unwrap_or(255);
        rgba.extend_from_slice(&[red, green, blue, alpha]);
    }
    Ok(())
}

fn read_u16(bytes: &[u8]) -> Result<u16, CodecError> {
    let mut buf = [0_u8; 2];
    buf.copy_from_slice(bytes.get(..2).ok_or(CodecError::Invalid("tRNS"))?);
    Ok(u16::from_be_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(text: &str) -> Result<Vec<u8>, CodecError> {
        if !text.len().is_multiple_of(2) {
            return Err(CodecError::Invalid("hex"));
        }
        let mut out = Vec::with_capacity(text.len() / 2);
        let bytes = text.as_bytes();
        let mut index = 0_usize;
        while index < bytes.len() {
            let hi = nibble(*bytes.get(index).ok_or(CodecError::Invalid("hex"))?)?;
            let lo = nibble(*bytes.get(index + 1).ok_or(CodecError::Invalid("hex"))?)?;
            out.push((hi << 4) | lo);
            index += 2;
        }
        Ok(out)
    }

    fn nibble(byte: u8) -> Result<u8, CodecError> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(CodecError::Invalid("hex")),
        }
    }

    fn stored_zlib(raw: &[u8]) -> Result<Vec<u8>, CodecError> {
        let len = u16::try_from(raw.len()).map_err(|_| CodecError::Invalid("stored"))?;
        let mut out = vec![0x78, 0x01, 0x01];
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(raw);
        out.extend_from_slice(&adler32(raw).to_be_bytes());
        Ok(out)
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut a = 1_u32;
        let mut b = 0_u32;
        for &byte in data {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    fn chunk(kind: [u8; 4], data: &[u8]) -> Result<Vec<u8>, CodecError> {
        let len = u32::try_from(data.len()).map_err(|_| CodecError::Invalid("chunk"))?;
        let mut out = Vec::new();
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc(&kind, data).to_be_bytes());
        Ok(out)
    }

    fn png(
        color: u8,
        width: u32,
        height: u32,
        raw: &[u8],
        palette: Option<&[u8]>,
        trns: Option<&[u8]>,
    ) -> Result<Vec<u8>, CodecError> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, color, 0, 0, 0]);
        let mut out = SIGNATURE.to_vec();
        out.extend(chunk(*b"IHDR", &ihdr)?);
        if let Some(palette) = palette {
            out.extend(chunk(*b"PLTE", palette)?);
        }
        if let Some(trns) = trns {
            out.extend(chunk(*b"tRNS", trns)?);
        }
        out.extend(chunk(*b"IDAT", &stored_zlib(raw)?)?);
        out.extend(chunk(*b"IEND", b"")?);
        Ok(out)
    }

    #[test]
    fn decodes_tiny_rgba_png() -> Result<(), CodecError> {
        let bytes = decode_hex(
            "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c48900000010494441547801010500faff00112233ff02140166b9e1fac10000000049454e44ae426082",
        )?;
        let image = decode_png(&bytes)?;
        assert_eq!(image.width(), 1);
        assert_eq!(image.height(), 1);
        assert_eq!(image.rgba(), [0x11, 0x22, 0x33, 0xFF]);
        Ok(())
    }

    #[test]
    fn decodes_filters_palette_and_transparency() -> Result<(), CodecError> {
        let sub = png(2, 2, 1, &[1, 10, 20, 30, 30, 30, 30], None, None)?;
        assert_eq!(decode_png(&sub)?.rgba(), [10, 20, 30, 255, 40, 50, 60, 255]);

        let up = png(0, 1, 2, &[0, 5, 2, 2], None, None)?;
        assert_eq!(decode_png(&up)?.rgba(), [5, 5, 5, 255, 7, 7, 7, 255]);

        let keyed = png(0, 1, 1, &[0, 9], None, Some(&[0x00, 0x09]))?;
        assert_eq!(decode_png(&keyed)?.rgba(), [9, 9, 9, 0]);

        let indexed = png(
            3,
            1,
            1,
            &[0, 1],
            Some(&[1, 2, 3, 4, 5, 6]),
            Some(&[255, 128]),
        )?;
        assert_eq!(decode_png(&indexed)?.rgba(), [4, 5, 6, 128]);

        let average = png(2, 1, 2, &[0, 10, 20, 30, 3, 9, 7, 7], None, None)?;
        assert_eq!(
            decode_png(&average)?.rgba(),
            [10, 20, 30, 255, 14, 17, 22, 255]
        );
        let paeth = png(2, 1, 2, &[0, 10, 20, 30, 4, 2, 2, 10], None, None)?;
        assert_eq!(
            decode_png(&paeth)?.rgba(),
            [10, 20, 30, 255, 12, 22, 40, 255]
        );
        Ok(())
    }

    #[test]
    fn rejects_truncated_and_oversized_chunks() -> Result<(), CodecError> {
        let bytes = decode_hex(
            "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c48900000010494441547801010500faff00112233ff02140166b9e1fac10000000049454e44ae426082",
        )?;
        assert_eq!(decode_png(&bytes[..20]), Err(CodecError::Truncated));
        assert_eq!(
            decode_png(b"not-a-png-file"),
            Err(CodecError::Invalid("signature"))
        );

        let mut oversized = SIGNATURE.to_vec();
        let too_big = u32::try_from(MAX_CHUNK_BYTES).map_err(|_| CodecError::Invalid("limit"))? + 1;
        oversized.extend_from_slice(&too_big.to_be_bytes());
        oversized.extend_from_slice(b"IHDR");
        assert_eq!(decode_png(&oversized), Err(CodecError::OversizedChunk));

        let mut bad_crc = bytes.clone();
        let crc_at = SIGNATURE.len() + 4 + 4 + 13;
        if let Some(byte) = bad_crc.get_mut(crc_at) {
            *byte ^= 0xff;
        }
        assert_eq!(decode_png(&bad_crc), Err(CodecError::BadChecksum));
        Ok(())
    }
}
