//! Non-interlaced PNG to straight RGBA8.
//!
//! Spec: PNG Specification (Second Edition) §5 (chunks) and §9 (filtering).

use crate::error::CodecError;
use crate::inflate::inflate_zlib;

/// Largest accepted `Length` field on one PNG chunk.
pub const MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;

/// Largest accepted decoded RGBA image, in bytes.
///
/// 64 MiB allows one 4096x4096 RGBA image (67,108,864 bytes is just over, so
/// 4096x4095 fits) or several large hero images per page while still bounding
/// a decompression bomb: every decoder checks this before allocating, and the
/// JPEG/GIF/WebP decoders also cap their own working memory at the same value.
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

pub(crate) const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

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

    /// Mutable straight RGBA8 pixels for crate-internal post-processing.
    pub(crate) fn rgba_mut(&mut self) -> &mut [u8] {
        &mut self.rgba
    }

    /// Byte length of a straight RGBA8 image, rejecting zero or oversized frames.
    pub(crate) fn checked_rgba_len(width: u32, height: u32) -> Result<usize, CodecError> {
        if width == 0 || height == 0 {
            return Err(CodecError::Invalid("dimensions"));
        }
        let width = usize::try_from(width).map_err(|_| CodecError::OversizedImage)?;
        let height = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
        width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|bytes| *bytes <= MAX_IMAGE_BYTES)
            .ok_or(CodecError::OversizedImage)
    }

    /// Wraps straight RGBA8 pixels after checking them against the frame size.
    /// Builds an image from already-decoded RGBA8 pixels, validating that
    /// the buffer length matches `width * height * 4`. Public so embedders
    /// that receive pixels from the sandboxed decoder process can reuse this
    /// crate's downscaling on them (HOST-12).
    ///
    /// # Errors
    /// Returns [`CodecError`] when the dimensions overflow or do not match
    /// the buffer.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, CodecError> {
        if rgba.len() != Self::checked_rgba_len(width, height)? {
            return Err(CodecError::Invalid("image data length"));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

pub(crate) struct Header {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) color: u8,
    pub(crate) bit_depth: u8,
    pub(crate) interlace: u8,
}

impl Header {
    fn channels(&self) -> Result<usize, CodecError> {
        match self.color {
            0 | 3 => Ok(1),
            2 => Ok(3),
            4 => Ok(2),
            6 => Ok(4),
            _ => Err(CodecError::Invalid("color type")),
        }
    }

    fn bits_per_pixel(&self) -> Result<usize, CodecError> {
        let channels = self.channels()?;
        if self.color == 3 {
            Ok(usize::from(self.bit_depth))
        } else {
            channels
                .checked_mul(usize::from(self.bit_depth))
                .ok_or(CodecError::OversizedImage)
        }
    }

    /// Filter byte distance between adjacent pixels (at least one byte).
    /// Spec: PNG (Second Edition) §9.2 (filter types).
    fn bytes_per_pixel(&self) -> Result<usize, CodecError> {
        if self.color == 3 {
            return Ok(1);
        }
        let channels = self.channels()?;
        channels
            .checked_mul(usize::from(self.bit_depth / 8))
            .ok_or(CodecError::OversizedImage)
    }

    /// Bytes in one unfiltered scanline of `width` pixels.
    /// Spec: PNG (Second Edition) §7.2 (scanlines).
    fn row_bytes_for(&self, width: usize) -> Result<usize, CodecError> {
        let bits = width
            .checked_mul(self.bits_per_pixel()?)
            .ok_or(CodecError::OversizedImage)?;
        Ok(bits.div_ceil(8))
    }

    fn row_bytes(&self) -> Result<usize, CodecError> {
        self.row_bytes_for(self.width)
    }
}

pub(crate) struct DecodedChunks {
    pub(crate) header: Header,
    pub(crate) palette: Option<Vec<u8>>,
    pub(crate) trns: Option<Vec<u8>>,
    pub(crate) idat: Vec<u8>,
}

/// Decodes a PNG file into RGBA8.
///
/// Accepts 8- and 16-bit color types (grayscale, RGB, grayscale+alpha, RGBA)
/// and 1-, 2-, 4-, or 8-bit indexed images, both non-interlaced and Adam7
/// interlaced. Ancillary chunks other than `tRNS` are ignored after their
/// CRC is checked. Critical chunks this decoder does not know are rejected.
/// 16-bit samples are scaled to 8-bit RGBA.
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
    let mut idat_started = false;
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
                if header.is_none() || palette.is_some() || trns.is_some() || idat_started {
                    return Err(CodecError::Invalid("PLTE"));
                }
                palette = Some(read_palette(data, header.as_ref())?);
            }
            b"tRNS" => {
                if header.is_none() || trns.is_some() || idat_started {
                    return Err(CodecError::Invalid("tRNS"));
                }
                trns = Some(read_trns(data, header.as_ref(), palette.as_deref())?);
            }
            b"IDAT" => {
                if header.is_none() || idat_closed {
                    return Err(CodecError::Invalid("IDAT"));
                }
                if header.as_ref().is_some_and(|h| h.color == 3) && palette.is_none() {
                    return Err(CodecError::Invalid("PLTE"));
                }
                idat_started = true;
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
                idat_closed = idat_started;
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

pub(crate) fn kind_array(kind: &[u8]) -> Result<[u8; 4], CodecError> {
    let mut array = [0_u8; 4];
    let bytes = kind.get(..4).ok_or(CodecError::Truncated)?;
    array.copy_from_slice(bytes);
    Ok(array)
}

pub(crate) fn read_u32(input: &[u8], pos: usize) -> Result<u32, CodecError> {
    let end = pos.checked_add(4).ok_or(CodecError::Truncated)?;
    let mut bytes = [0_u8; 4];
    bytes.copy_from_slice(input.get(pos..end).ok_or(CodecError::Truncated)?);
    Ok(u32::from_be_bytes(bytes))
}

pub(crate) fn png_crc(kind: &[u8], data: &[u8]) -> u32 {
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

pub(crate) fn read_header(data: &[u8]) -> Result<Header, CodecError> {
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
    if !matches!(color, 0 | 2 | 3 | 4 | 6) {
        return Err(CodecError::Invalid("color type"));
    }
    let valid_depth = if color == 3 {
        matches!(bit_depth, 1 | 2 | 4 | 8)
    } else {
        matches!(bit_depth, 8 | 16)
    };
    if !valid_depth {
        return Err(CodecError::Unsupported("bit depth"));
    }
    if compression != 0 {
        return Err(CodecError::Unsupported("compression method"));
    }
    if filter != 0 {
        return Err(CodecError::Unsupported("filter method"));
    }
    if interlace > 1 {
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
        bit_depth,
        interlace,
    })
}

/// Spec: PNG (Second Edition) §11.2.3 (PLTE).
pub(crate) fn read_palette(data: &[u8], header: Option<&Header>) -> Result<Vec<u8>, CodecError> {
    let header = header.ok_or(CodecError::Invalid("PLTE"))?;
    let max_entries = if header.color == 3 {
        1_usize << header.bit_depth
    } else {
        256
    };
    if matches!(header.color, 0 | 4)
        || data.is_empty()
        || data.len() > max_entries * 3
        || !data.len().is_multiple_of(3)
    {
        return Err(CodecError::Invalid("PLTE"));
    }
    Ok(data.to_vec())
}

pub(crate) fn read_trns(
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

pub(crate) enum Samples {
    /// Packed indexed pixels unpacked to one index byte per pixel.
    Indexed(Vec<u8>),
    /// Row-major 8-bit or big-endian 16-bit samples without row filter bytes.
    Bytes(Vec<u8>),
}

/// Filters operate on whole bytes even for packed indices.
/// Spec: PNG (Second Edition) §9.2 (filter types).
pub(crate) fn decode_samples(chunks: &DecodedChunks) -> Result<Samples, CodecError> {
    let header = &chunks.header;
    let bpp = header.bytes_per_pixel()?;
    let indexed = header.color == 3;
    if header.interlace == 1 {
        return decode_interlaced(chunks, bpp, indexed);
    }
    let stride = header.row_bytes()?;
    let row = stride.checked_add(1).ok_or(CodecError::OversizedImage)?;
    let expected = row
        .checked_mul(header.height)
        .ok_or(CodecError::OversizedImage)?;
    if expected > MAX_IMAGE_BYTES {
        return Err(CodecError::OversizedImage);
    }
    let raw = inflate_zlib(&chunks.idat, expected)?;
    if raw.len() != expected {
        return Err(CodecError::Invalid("image data length"));
    }
    let filtered = unfilter(&raw, header.height, stride, bpp)?;
    if indexed {
        Ok(Samples::Indexed(unpack_indexed_rows(
            &filtered,
            header.width,
            header.height,
            stride,
            header.bit_depth,
        )?))
    } else {
        Ok(Samples::Bytes(filtered))
    }
}

/// Adam7 pass starting column, row, and increments.
/// Spec: PNG (Second Edition) §8.2 (interlaced data order).
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

fn pass_extent(full: usize, start: usize, step: usize) -> usize {
    if full <= start {
        0
    } else {
        (full - start).div_ceil(step)
    }
}

#[allow(clippy::too_many_lines)]
fn decode_interlaced(
    chunks: &DecodedChunks,
    bpp: usize,
    indexed: bool,
) -> Result<Samples, CodecError> {
    let header = &chunks.header;
    let mut passes = Vec::with_capacity(ADAM7.len());
    let mut expected = 0_usize;
    for &(x0, y0, dx, dy) in &ADAM7 {
        let width = pass_extent(header.width, x0, dx);
        let height = pass_extent(header.height, y0, dy);
        if width == 0 || height == 0 {
            continue;
        }
        let stride = header.row_bytes_for(width)?;
        let raw_len = stride
            .checked_add(1)
            .and_then(|row| row.checked_mul(height))
            .ok_or(CodecError::OversizedImage)?;
        expected = expected
            .checked_add(raw_len)
            .ok_or(CodecError::OversizedImage)?;
        passes.push((x0, y0, dx, dy, width, height, stride, raw_len));
    }
    if expected > MAX_IMAGE_BYTES {
        return Err(CodecError::OversizedImage);
    }
    let raw = inflate_zlib(&chunks.idat, expected)?;
    if raw.len() != expected {
        return Err(CodecError::Invalid("image data length"));
    }
    let pixels = header
        .width
        .checked_mul(header.height)
        .ok_or(CodecError::OversizedImage)?;
    if indexed {
        let mut indices = vec![0_u8; pixels];
        let mut cursor = 0_usize;
        for &(x0, y0, dx, dy, width, height, stride, raw_len) in &passes {
            let pass_raw = raw
                .get(cursor..cursor.saturating_add(raw_len))
                .ok_or(CodecError::Truncated)?;
            cursor += raw_len;
            let filtered = unfilter(pass_raw, height, stride, bpp)?;
            let pass_indices =
                unpack_indexed_rows(&filtered, width, height, stride, header.bit_depth)?;
            for py in 0..height {
                let y = y0 + py * dy;
                if y >= header.height {
                    break;
                }
                for px in 0..width {
                    let x = x0 + px * dx;
                    if x >= header.width {
                        break;
                    }
                    let index = pass_indices
                        .get(py * width + px)
                        .copied()
                        .ok_or(CodecError::Invalid("samples"))?;
                    let slot = indices
                        .get_mut(y * header.width + x)
                        .ok_or(CodecError::Invalid("samples"))?;
                    *slot = index;
                }
            }
        }
        Ok(Samples::Indexed(indices))
    } else {
        let total = pixels.checked_mul(bpp).ok_or(CodecError::OversizedImage)?;
        let mut samples = vec![0_u8; total];
        let mut cursor = 0_usize;
        for &(x0, y0, dx, dy, width, height, stride, raw_len) in &passes {
            let pass_raw = raw
                .get(cursor..cursor.saturating_add(raw_len))
                .ok_or(CodecError::Truncated)?;
            cursor += raw_len;
            let filtered = unfilter(pass_raw, height, stride, bpp)?;
            for py in 0..height {
                let y = y0 + py * dy;
                if y >= header.height {
                    break;
                }
                for px in 0..width {
                    let x = x0 + px * dx;
                    if x >= header.width {
                        break;
                    }
                    let from = (py * stride)
                        .checked_add(px * bpp)
                        .ok_or(CodecError::Invalid("samples"))?;
                    let to = (y * header.width + x)
                        .checked_mul(bpp)
                        .ok_or(CodecError::Invalid("samples"))?;
                    let source = filtered
                        .get(from..from + bpp)
                        .ok_or(CodecError::Invalid("samples"))?;
                    let target = samples
                        .get_mut(to..to + bpp)
                        .ok_or(CodecError::Invalid("samples"))?;
                    target.copy_from_slice(source);
                }
            }
        }
        Ok(Samples::Bytes(samples))
    }
}

fn unpack_indexed_rows(
    filtered: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    bit_depth: u8,
) -> Result<Vec<u8>, CodecError> {
    let bits = usize::from(bit_depth);
    if !matches!(bits, 1 | 2 | 4 | 8) {
        return Err(CodecError::Invalid("bit depth"));
    }
    let mask = if bits == 8 {
        0xFF_u8
    } else {
        u8::MAX >> (8 - bits)
    };
    let total = width
        .checked_mul(height)
        .ok_or(CodecError::OversizedImage)?;
    let mut indices = Vec::new();
    indices
        .try_reserve_exact(total)
        .map_err(|_| CodecError::OversizedImage)?;
    for y in 0..height {
        let row_start = y.checked_mul(stride).ok_or(CodecError::OversizedImage)?;
        let row_end = row_start
            .checked_add(stride)
            .ok_or(CodecError::OversizedImage)?;
        let row = filtered
            .get(row_start..row_end)
            .ok_or(CodecError::Truncated)?;
        for x in 0..width {
            let bit = x.checked_mul(bits).ok_or(CodecError::Invalid("samples"))?;
            let byte = row
                .get(bit / 8)
                .copied()
                .ok_or(CodecError::Invalid("samples"))?;
            let shift = 8 - bits - bit % 8;
            indices.push((byte >> shift) & mask);
        }
    }
    Ok(indices)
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

pub(crate) fn expand_rgba(chunks: &DecodedChunks, samples: &Samples) -> Result<Image, CodecError> {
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
    let header = &chunks.header;
    match (header.color, header.bit_depth, samples) {
        (3, _, Samples::Indexed(indices)) => {
            if indices.len() != pixel_count {
                return Err(CodecError::Invalid("image data length"));
            }
            expand_indexed(indices, chunks, &mut rgba)?;
        }
        (3, _, Samples::Bytes(_)) => {
            return Err(CodecError::Invalid("image data length"));
        }
        (0, 8, Samples::Bytes(data)) => {
            expand_gray(data, chunks.trns.as_deref(), &mut rgba)?;
        }
        (0, 16, Samples::Bytes(data)) => {
            expand_gray16(data, chunks.trns.as_deref(), &mut rgba)?;
        }
        (2, 8, Samples::Bytes(data)) => {
            expand_rgb(data, chunks.trns.as_deref(), &mut rgba)?;
        }
        (2, 16, Samples::Bytes(data)) => {
            expand_rgb16(data, chunks.trns.as_deref(), &mut rgba)?;
        }
        (4, 8, Samples::Bytes(data)) => expand_gray_alpha(data, &mut rgba)?,
        (4, 16, Samples::Bytes(data)) => expand_gray_alpha16(data, &mut rgba)?,
        (6, 8, Samples::Bytes(data)) => rgba.extend_from_slice(data),
        (6, 16, Samples::Bytes(data)) => expand_rgba16(data, &mut rgba)?,
        _ => return Err(CodecError::Invalid("color type")),
    }
    let rgba_len = pixel_count
        .checked_mul(4)
        .ok_or(CodecError::OversizedImage)?;
    if rgba.len() != rgba_len {
        return Err(CodecError::Invalid("image data length"));
    }
    Ok(Image {
        width: u32::try_from(header.width).map_err(|_| CodecError::OversizedImage)?,
        height: u32::try_from(header.height).map_err(|_| CodecError::OversizedImage)?,
        rgba,
    })
}

fn scale16(value: u16) -> u8 {
    let scaled = (u32::from(value) * 255 + 32_767) / 65_535;
    u8::try_from(scaled).unwrap_or(255)
}

fn read_be16_at(bytes: &[u8], offset: usize) -> Result<u16, CodecError> {
    let end = offset
        .checked_add(2)
        .ok_or(CodecError::Invalid("samples"))?;
    let raw: [u8; 2] = bytes
        .get(offset..end)
        .ok_or(CodecError::Invalid("samples"))?
        .try_into()
        .map_err(|_| CodecError::Invalid("samples"))?;
    Ok(u16::from_be_bytes(raw))
}

fn trns_gray16(trns: Option<&[u8]>) -> Result<Option<u16>, CodecError> {
    match trns {
        Some(bytes) => Ok(Some(read_u16(bytes)?)),
        None => Ok(None),
    }
}

fn trns_rgb16(trns: Option<&[u8]>) -> Result<Option<(u16, u16, u16)>, CodecError> {
    match trns {
        Some(bytes) => {
            if bytes.len() != 6 {
                return Err(CodecError::Invalid("tRNS"));
            }
            Ok(Some((
                read_u16(bytes)?,
                read_u16(&bytes[2..])?,
                read_u16(&bytes[4..])?,
            )))
        }
        None => Ok(None),
    }
}

fn expand_gray16(data: &[u8], trns: Option<&[u8]>, rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    if !data.len().is_multiple_of(2) {
        return Err(CodecError::Invalid("samples"));
    }
    let key = trns_gray16(trns)?;
    let mut index = 0_usize;
    while index < data.len() {
        let sample = read_be16_at(data, index)?;
        let gray = scale16(sample);
        let alpha = if key == Some(sample) { 0 } else { 255 };
        rgba.extend_from_slice(&[gray, gray, gray, alpha]);
        index += 2;
    }
    Ok(())
}

fn expand_rgb16(data: &[u8], trns: Option<&[u8]>, rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    if !data.len().is_multiple_of(6) {
        return Err(CodecError::Invalid("samples"));
    }
    let key = trns_rgb16(trns)?;
    let mut index = 0_usize;
    while index < data.len() {
        let red = read_be16_at(data, index)?;
        let green = read_be16_at(data, index + 2)?;
        let blue = read_be16_at(data, index + 4)?;
        let alpha = if key == Some((red, green, blue)) {
            0
        } else {
            255
        };
        rgba.extend_from_slice(&[scale16(red), scale16(green), scale16(blue), alpha]);
        index += 6;
    }
    Ok(())
}

fn expand_gray_alpha16(data: &[u8], rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    if !data.len().is_multiple_of(4) {
        return Err(CodecError::Invalid("samples"));
    }
    let mut index = 0_usize;
    while index < data.len() {
        let gray = scale16(read_be16_at(data, index)?);
        let alpha = scale16(read_be16_at(data, index + 2)?);
        rgba.extend_from_slice(&[gray, gray, gray, alpha]);
        index += 4;
    }
    Ok(())
}

fn expand_rgba16(data: &[u8], rgba: &mut Vec<u8>) -> Result<(), CodecError> {
    if !data.len().is_multiple_of(8) {
        return Err(CodecError::Invalid("samples"));
    }
    let mut index = 0_usize;
    while index < data.len() {
        for channel in 0..4 {
            let sample = read_be16_at(data, index + channel * 2)?;
            rgba.push(scale16(sample));
        }
        index += 8;
    }
    Ok(())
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

/// Decode each row most-significant index first and ignore the final padding
/// bits. Palette entries beyond the transparency table are fully opaque.
/// Spec: PNG (Second Edition) §7.2, §11.2.3 (PLTE), §11.3.2.1 (tRNS).
fn expand_indexed(
    indices: &[u8],
    chunks: &DecodedChunks,
    rgba: &mut Vec<u8>,
) -> Result<(), CodecError> {
    let palette = chunks
        .palette
        .as_deref()
        .ok_or(CodecError::Invalid("PLTE"))?;
    let (colors, _) = palette.as_chunks::<3>();
    let alphas = chunks.trns.as_deref().unwrap_or_default();
    for &index in indices {
        let index = usize::from(index);
        let rgb = colors
            .get(index)
            .ok_or(CodecError::Invalid("palette index"))?;
        rgba.extend_from_slice(rgb);
        rgba.push(alphas.get(index).copied().unwrap_or(255));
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
        bit_depth: u8,
        color: u8,
        width: u32,
        height: u32,
        raw: &[u8],
        palette: Option<&[u8]>,
        trns: Option<&[u8]>,
    ) -> Result<Vec<u8>, CodecError> {
        png_interlaced(bit_depth, color, width, height, 0, raw, palette, trns)
    }

    #[allow(clippy::too_many_arguments)]
    fn png_interlaced(
        bit_depth: u8,
        color: u8,
        width: u32,
        height: u32,
        interlace: u8,
        raw: &[u8],
        palette: Option<&[u8]>,
        trns: Option<&[u8]>,
    ) -> Result<Vec<u8>, CodecError> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[bit_depth, color, 0, 0, interlace]);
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
    fn decodes_16_bit_color_types_and_transparency() -> Result<(), CodecError> {
        let gray = png(16, 0, 1, 1, &[0, 0x80, 0x00], None, None)?;
        assert_eq!(decode_png(&gray)?.rgba(), [128, 128, 128, 255]);

        let rgb_key = [0x40, 0x00, 0x80, 0x00, 0xC0, 0x00];
        let mut rgb_raw = vec![0_u8];
        rgb_raw.extend_from_slice(&rgb_key);
        rgb_raw.push(0);
        rgb_raw.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00, 0x80, 0x00]);
        let rgb = png(16, 2, 1, 2, &rgb_raw, None, Some(&rgb_key))?;
        assert_eq!(
            decode_png(&rgb)?.rgba(),
            [64, 128, 191, 0, 255, 0, 128, 255]
        );

        let gray_alpha = png(16, 4, 1, 1, &[0, 0x40, 0x00, 0xC0, 0x00], None, None)?;
        assert_eq!(decode_png(&gray_alpha)?.rgba(), [64, 64, 64, 191]);

        let rgba = png(
            16,
            6,
            1,
            1,
            &[0, 0x00, 0x00, 0x80, 0x00, 0xFF, 0xFF, 0x80, 0x00],
            None,
            None,
        )?;
        assert_eq!(decode_png(&rgba)?.rgba(), [0, 128, 255, 128]);

        let truncated = png(16, 2, 1, 1, &[0, 0x00], None, None)?;
        assert_eq!(
            decode_png(&truncated),
            Err(CodecError::Invalid("image data length"))
        );
        Ok(())
    }

    #[test]
    fn decodes_adam7_interlaced_rgba8_passes() -> Result<(), CodecError> {
        let p00 = [10_u8, 20, 30, 40];
        let p10 = [50_u8, 60, 70, 80];
        let p01 = [90_u8, 100, 110, 120];
        let p11 = [130_u8, 140, 150, 160];
        let mut raw = vec![0];
        raw.extend_from_slice(&p00);
        raw.push(0);
        raw.extend_from_slice(&p10);
        raw.push(0);
        raw.extend_from_slice(&p01);
        raw.extend_from_slice(&p11);
        let bytes = png_interlaced(8, 6, 2, 2, 1, &raw, None, None)?;
        let image = decode_png(&bytes)?;
        assert_eq!((image.width(), image.height()), (2, 2));
        let expected = [p00, p10, p01, p11].concat();
        assert_eq!(image.rgba(), expected);
        Ok(())
    }

    #[test]
    fn decodes_adam7_interlaced_indexed_passes() -> Result<(), CodecError> {
        let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        // 2x2 2-bit indices: (0,0)=1, (1,0)=2, (0,1)=3, (1,1)=0.
        let raw = [0, 1 << 6, 0, 2 << 6, 0, 3 << 6];
        let bytes = png_interlaced(2, 3, 2, 2, 1, &raw, Some(&palette), None)?;
        let image = decode_png(&bytes)?;
        assert_eq!(
            image.rgba(),
            [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 255]
        );
        Ok(())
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
        let sub = png(8, 2, 2, 1, &[1, 10, 20, 30, 30, 30, 30], None, None)?;
        assert_eq!(decode_png(&sub)?.rgba(), [10, 20, 30, 255, 40, 50, 60, 255]);

        let up = png(8, 0, 1, 2, &[0, 5, 2, 2], None, None)?;
        assert_eq!(decode_png(&up)?.rgba(), [5, 5, 5, 255, 7, 7, 7, 255]);

        let keyed = png(8, 0, 1, 1, &[0, 9], None, Some(&[0x00, 0x09]))?;
        assert_eq!(decode_png(&keyed)?.rgba(), [9, 9, 9, 0]);

        let indexed = png(
            8,
            3,
            1,
            1,
            &[0, 1],
            Some(&[1, 2, 3, 4, 5, 6]),
            Some(&[255, 128]),
        )?;
        assert_eq!(decode_png(&indexed)?.rgba(), [4, 5, 6, 128]);

        let average = png(8, 2, 1, 2, &[0, 10, 20, 30, 3, 9, 7, 7], None, None)?;
        assert_eq!(
            decode_png(&average)?.rgba(),
            [10, 20, 30, 255, 14, 17, 22, 255]
        );
        let paeth = png(8, 2, 1, 2, &[0, 10, 20, 30, 4, 2, 2, 10], None, None)?;
        assert_eq!(
            decode_png(&paeth)?.rgba(),
            [10, 20, 30, 255, 12, 22, 40, 255]
        );
        Ok(())
    }

    #[test]
    fn single_palette_entry_ignores_nonzero_row_padding() -> Result<(), CodecError> {
        let bytes = png(1, 3, 1, 1, &[0, 0x7f], Some(&[0, 128, 0]), None)?;
        assert_eq!(decode_png(&bytes)?.rgba(), [0, 128, 0, 255]);
        Ok(())
    }

    #[test]
    fn two_bit_indices_restart_each_row_after_byte_filtering() -> Result<(), CodecError> {
        let palette = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        // Sub reconstructs 1b 7f, then Up reconstructs e4 80.
        let raw = [1, 0x1b, 0x64, 2, 0xc9, 1];
        let bytes = png(2, 3, 5, 2, &raw, Some(&palette), Some(&[0, 127]))?;
        let a = [1, 2, 3, 0];
        let b = [4, 5, 6, 127];
        let c = [7, 8, 9, 255];
        let d = [10, 11, 12, 255];
        assert_eq!(
            decode_png(&bytes)?.rgba(),
            [a, b, c, d, b, d, c, b, a, c].concat()
        );
        Ok(())
    }

    #[test]
    fn four_bit_samples_use_high_then_low_nibbles() -> Result<(), CodecError> {
        let palette: Vec<_> = (0..48).collect();
        let bytes = png(4, 3, 3, 1, &[0, 0xf1, 0x80], Some(&palette), None)?;
        assert_eq!(
            decode_png(&bytes)?.rgba(),
            [45, 46, 47, 255, 3, 4, 5, 255, 24, 25, 26, 255]
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_palette_sizes_indices_and_transparency() -> Result<(), CodecError> {
        for depth in [1, 2, 4] {
            let colors = vec![0; ((1_usize << depth) + 1) * 3];
            let bytes = png(depth, 3, 1, 1, &[0, 0], Some(&colors), None)?;
            assert_eq!(decode_png(&bytes), Err(CodecError::Invalid("PLTE")));
        }
        let palette = Some([0, 0, 0].as_slice());
        let missing = png(1, 3, 1, 1, &[0, 0], None, None)?;
        assert_eq!(decode_png(&missing), Err(CodecError::Invalid("PLTE")));
        let index = png(1, 3, 1, 1, &[0, 0x80], palette, None)?;
        assert_eq!(
            decode_png(&index),
            Err(CodecError::Invalid("palette index"))
        );
        let alpha = png(1, 3, 1, 1, &[0, 0], palette, Some(&[1, 2]))?;
        assert_eq!(decode_png(&alpha), Err(CodecError::Invalid("tRNS")));
        Ok(())
    }

    #[test]
    fn packed_indices_preserve_image_and_inflation_limits() -> Result<(), CodecError> {
        let palette = Some([0, 0, 0].as_slice());
        // 8192x2049 RGBA is 67,141,632 bytes, past the 64 MiB cap.
        let oversized = png(1, 3, 8192, 2049, &[0, 0], palette, None)?;
        assert_eq!(decode_png(&oversized), Err(CodecError::OversizedImage));
        let extra = png(1, 3, 2, 1, &[0, 0, 0], palette, None)?;
        assert_eq!(decode_png(&extra), Err(CodecError::OversizedOutput));
        let short = png(1, 3, 9, 1, &[0, 0], palette, None)?;
        assert_eq!(
            decode_png(&short),
            Err(CodecError::Invalid("image data length"))
        );
        for (depth, color) in [(1, 2), (2, 6), (4, 4), (3, 3), (0, 3), (16, 3)] {
            let bytes = png(depth, color, 1, 1, &[0, 0], palette, None)?;
            assert_eq!(
                decode_png(&bytes),
                Err(CodecError::Unsupported("bit depth"))
            );
        }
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
