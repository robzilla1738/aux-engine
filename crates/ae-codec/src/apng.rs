//! Clean-room APNG decoder (`acTL`, `fcTL`, `fdAT`) reusing `crate::png`.
//!
//! Spec: PNG Specification (Third Edition) §5.6 (animation control and frame
//! control), §11.3.7 (`acTL`, `fcTL`, `fdAT`).

use crate::animation::{
    AnimatedImage, AnimationFrame, LoopCount, blit_rgba_rect, check_animation_budget, clear_rect,
};
use crate::error::CodecError;
use crate::png::{
    DecodedChunks, Header, Image, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, SIGNATURE, decode_samples,
    expand_rgba, kind_array, png_crc, read_header, read_palette, read_trns, read_u32,
};

const DISPOSE_NONE: u8 = 0;
const DISPOSE_BACKGROUND: u8 = 1;
const DISPOSE_PREVIOUS: u8 = 2;

const BLEND_SOURCE: u8 = 0;
const BLEND_OVER: u8 = 1;

struct FrameControl {
    width: usize,
    height: usize,
    x_offset: usize,
    y_offset: usize,
    duration_ms: u32,
    dispose_op: u8,
    blend_op: u8,
    data: Vec<u8>,
}

/// Decodes an APNG byte stream into full-canvas composited frames.
///
/// Returns `Ok(None)` when the PNG carries no `acTL` chunk so callers can fall
/// back to still-image [`crate::decode_png`].
#[allow(clippy::too_many_lines)]
pub(crate) fn decode_apng(input: &[u8]) -> Result<Option<AnimatedImage>, CodecError> {
    let signature = input.get(..SIGNATURE.len()).ok_or(CodecError::Truncated)?;
    if signature != SIGNATURE {
        return Err(CodecError::Invalid("signature"));
    }
    let rest = &input[SIGNATURE.len()..];
    let mut pos = 0_usize;
    let mut header: Option<Header> = None;
    let mut palette: Option<Vec<u8>> = None;
    let mut trns: Option<Vec<u8>> = None;
    let mut num_frames: Option<u32> = None;
    let mut num_plays: u32 = 0;
    let mut next_seq: u32 = 0;
    let mut saw_idat = false;
    let mut saw_iend = false;
    let mut frames: Vec<FrameControl> = Vec::new();
    let mut idat_is_frame_zero = false;
    let mut active_is_idat = false;

    while pos < rest.len() {
        if saw_iend {
            return Err(CodecError::Invalid("trailing bytes"));
        }
        let length = read_u32(rest, pos)?;
        let length_usize = usize::try_from(length).map_err(|_| CodecError::OversizedChunk)?;
        if length_usize > MAX_CHUNK_BYTES {
            return Err(CodecError::OversizedChunk);
        }
        let data_at = pos.checked_add(8).ok_or(CodecError::Truncated)?;
        let data_end = data_at
            .checked_add(length_usize)
            .ok_or(CodecError::Truncated)?;
        let crc_end = data_end.checked_add(4).ok_or(CodecError::Truncated)?;
        if crc_end > rest.len() {
            return Err(CodecError::Truncated);
        }
        let kind_bytes = rest.get(pos + 4..data_at).ok_or(CodecError::Truncated)?;
        let data = rest.get(data_at..data_end).ok_or(CodecError::Truncated)?;
        let stored = read_u32(rest, data_end)?;
        if png_crc(kind_bytes, data) != stored {
            return Err(CodecError::BadChecksum);
        }
        let kind = kind_array(kind_bytes)?;
        match &kind {
            b"IHDR" => {
                if header.is_some() || pos != 0 {
                    return Err(CodecError::Invalid("IHDR"));
                }
                header = Some(read_header(data)?);
            }
            b"PLTE" => {
                if header.is_none() || palette.is_some() || trns.is_some() || saw_idat {
                    return Err(CodecError::Invalid("PLTE"));
                }
                palette = Some(read_palette(data, header.as_ref())?);
            }
            b"tRNS" => {
                if header.is_none() || trns.is_some() || saw_idat {
                    return Err(CodecError::Invalid("tRNS"));
                }
                trns = Some(read_trns(data, header.as_ref(), palette.as_deref())?);
            }
            b"acTL" => {
                if header.is_none() || num_frames.is_some() || saw_idat || data.len() != 8 {
                    return Err(CodecError::Invalid("acTL"));
                }
                let count = read_u32(data, 0)?;
                if count == 0 {
                    return Err(CodecError::Invalid("acTL"));
                }
                num_frames = Some(count);
                num_plays = read_u32(data, 4)?;
            }
            b"fcTL" => {
                let ihdr = header.as_ref().ok_or(CodecError::Invalid("fcTL"))?;
                if num_frames.is_none() {
                    return Err(CodecError::Invalid("fcTL"));
                }
                let fc = parse_fctl(data, ihdr, &mut next_seq, !saw_idat)?;
                if saw_idat {
                    active_is_idat = false;
                } else {
                    if idat_is_frame_zero {
                        return Err(CodecError::Invalid("fcTL"));
                    }
                    idat_is_frame_zero = true;
                    active_is_idat = true;
                }
                frames.push(fc);
            }
            b"IDAT" => {
                let Some(_ihdr) = header.as_ref() else {
                    return Err(CodecError::Invalid("IDAT"));
                };
                if num_frames.is_none() {
                    return Ok(None);
                }
                saw_idat = true;
                if idat_is_frame_zero && active_is_idat {
                    let frame = frames.last_mut().ok_or(CodecError::Invalid("IDAT"))?;
                    append_bounded(&mut frame.data, data)?;
                }
            }
            b"fdAT" => {
                if num_frames.is_none() || !saw_idat || active_is_idat {
                    return Err(CodecError::Invalid("fdAT"));
                }
                if data.len() < 4 {
                    return Err(CodecError::Invalid("fdAT"));
                }
                let seq = read_u32(data, 0)?;
                if seq != next_seq {
                    return Err(CodecError::Invalid("fdAT sequence"));
                }
                next_seq = next_seq
                    .checked_add(1)
                    .ok_or(CodecError::Invalid("fdAT sequence"))?;
                let frame = frames.last_mut().ok_or(CodecError::Invalid("fdAT"))?;
                append_bounded(&mut frame.data, &data[4..])?;
            }
            b"IEND" => {
                if header.is_none() || !saw_idat || !data.is_empty() {
                    return Err(CodecError::Invalid("IEND"));
                }
                saw_iend = true;
            }
            _ => {
                if kind[0].is_ascii_uppercase() {
                    return Err(CodecError::Unsupported("critical chunk"));
                }
                if saw_idat && active_is_idat {
                    active_is_idat = false;
                }
            }
        }
        pos = crc_end;
    }

    if !saw_iend {
        return Err(CodecError::Truncated);
    }
    let Some(expected_frames) = num_frames else {
        return Ok(None);
    };
    let ihdr = header.ok_or(CodecError::Invalid("IHDR"))?;
    if frames.is_empty() || frames.len() != usize::try_from(expected_frames).unwrap_or(usize::MAX) {
        return Err(CodecError::Invalid("acTL frame count"));
    }
    let canvas_width = ihdr.width;
    let canvas_height = ihdr.height;
    let out_w = u32::try_from(canvas_width).map_err(|_| CodecError::OversizedImage)?;
    let out_h = u32::try_from(canvas_height).map_err(|_| CodecError::OversizedImage)?;
    let canvas_len = Image::checked_rgba_len(out_w, out_h)?;

    let mut canvas = Vec::new();
    canvas
        .try_reserve_exact(canvas_len)
        .map_err(|_| CodecError::OversizedImage)?;
    canvas.resize(canvas_len, 0);

    let mut out_frames = Vec::with_capacity(frames.len().min(64));
    let mut accumulated_bytes = 0_usize;

    for (idx, frame) in frames.into_iter().enumerate() {
        accumulated_bytes =
            check_animation_budget(accumulated_bytes, out_frames.len(), canvas_len)?;
        let effective_dispose = if idx == 0 && frame.dispose_op == DISPOSE_PREVIOUS {
            DISPOSE_BACKGROUND
        } else {
            frame.dispose_op
        };
        let saved_region = if effective_dispose == DISPOSE_PREVIOUS {
            Some(snapshot_rect(
                &canvas,
                canvas_width,
                frame.x_offset,
                frame.y_offset,
                frame.width,
                frame.height,
            ))
        } else {
            None
        };

        let frame_chunks = DecodedChunks {
            header: Header {
                width: frame.width,
                height: frame.height,
                color: ihdr.color,
                bit_depth: ihdr.bit_depth,
                interlace: ihdr.interlace,
            },
            palette: palette.clone(),
            trns: trns.clone(),
            idat: frame.data,
        };
        let samples = decode_samples(&frame_chunks)?;
        let frame_image = expand_rgba(&frame_chunks, &samples)?;
        blit_rgba_rect(
            &mut canvas,
            canvas_width,
            canvas_height,
            frame_image.rgba(),
            frame.width,
            frame.height,
            frame.x_offset,
            frame.y_offset,
            frame.blend_op == BLEND_OVER,
        )?;
        out_frames.push(AnimationFrame {
            image: Image::from_rgba(out_w, out_h, canvas.clone())?,
            duration_ms: frame.duration_ms,
        });

        match effective_dispose {
            DISPOSE_NONE => {}
            DISPOSE_BACKGROUND => clear_rect(
                &mut canvas,
                canvas_width,
                canvas_height,
                frame.x_offset,
                frame.y_offset,
                frame.width,
                frame.height,
            ),
            DISPOSE_PREVIOUS => {
                if let Some(saved) = saved_region {
                    restore_rect(
                        &mut canvas,
                        canvas_width,
                        frame.x_offset,
                        frame.y_offset,
                        frame.width,
                        frame.height,
                        &saved,
                    );
                }
            }
            _ => return Err(CodecError::Invalid("fcTL dispose_op")),
        }
    }

    let loop_count = if num_plays == 0 {
        LoopCount::Infinite
    } else {
        LoopCount::Finite(num_plays)
    };
    Ok(Some(AnimatedImage {
        width: out_w,
        height: out_h,
        loop_count,
        frames: out_frames,
    }))
}

fn append_bounded(target: &mut Vec<u8>, data: &[u8]) -> Result<(), CodecError> {
    if target
        .len()
        .checked_add(data.len())
        .ok_or(CodecError::OversizedChunk)?
        > MAX_IMAGE_BYTES
    {
        return Err(CodecError::OversizedChunk);
    }
    target.extend_from_slice(data);
    Ok(())
}

fn parse_fctl(
    data: &[u8],
    ihdr: &Header,
    next_seq: &mut u32,
    before_idat: bool,
) -> Result<FrameControl, CodecError> {
    if data.len() != 26 {
        return Err(CodecError::Invalid("fcTL"));
    }
    let seq = read_u32(data, 0)?;
    if seq != *next_seq {
        return Err(CodecError::Invalid("fcTL sequence"));
    }
    *next_seq = next_seq
        .checked_add(1)
        .ok_or(CodecError::Invalid("fcTL sequence"))?;
    let width = usize::try_from(read_u32(data, 4)?).map_err(|_| CodecError::OversizedImage)?;
    let height = usize::try_from(read_u32(data, 8)?).map_err(|_| CodecError::OversizedImage)?;
    let x_offset = usize::try_from(read_u32(data, 12)?).map_err(|_| CodecError::OversizedImage)?;
    let y_offset = usize::try_from(read_u32(data, 16)?).map_err(|_| CodecError::OversizedImage)?;
    let delay_num = u16::from_be_bytes([data[20], data[21]]);
    let delay_den = u16::from_be_bytes([data[22], data[23]]);
    let dispose_op = data[24];
    let blend_op = data[25];

    if width == 0 || height == 0 {
        return Err(CodecError::Invalid("fcTL dimensions"));
    }
    let right = x_offset
        .checked_add(width)
        .ok_or(CodecError::Invalid("fcTL bounds"))?;
    let bottom = y_offset
        .checked_add(height)
        .ok_or(CodecError::Invalid("fcTL bounds"))?;
    if right > ihdr.width || bottom > ihdr.height {
        return Err(CodecError::Invalid("fcTL bounds"));
    }
    if before_idat
        && (x_offset != 0 || y_offset != 0 || width != ihdr.width || height != ihdr.height)
    {
        return Err(CodecError::Invalid("fcTL initial frame"));
    }
    if !matches!(
        dispose_op,
        DISPOSE_NONE | DISPOSE_BACKGROUND | DISPOSE_PREVIOUS
    ) {
        return Err(CodecError::Invalid("fcTL dispose_op"));
    }
    if !matches!(blend_op, BLEND_SOURCE | BLEND_OVER) {
        return Err(CodecError::Invalid("fcTL blend_op"));
    }
    let den = u64::from(if delay_den == 0 { 100 } else { delay_den });
    let ms = (u64::from(delay_num) * 1000 + den / 2) / den;
    let duration_ms = u32::try_from(ms.min(u64::from(u32::MAX))).unwrap_or(u32::MAX);

    Ok(FrameControl {
        width,
        height,
        x_offset,
        y_offset,
        duration_ms,
        dispose_op,
        blend_op,
        data: Vec::new(),
    })
}

fn snapshot_rect(
    canvas: &[u8],
    canvas_width: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(width.saturating_mul(height).saturating_mul(4));
    for row in y..y.saturating_add(height) {
        let start = row
            .saturating_mul(canvas_width)
            .saturating_add(x)
            .saturating_mul(4);
        let end = start.saturating_add(width.saturating_mul(4));
        if let Some(slice) = canvas.get(start..end) {
            out.extend_from_slice(slice);
        }
    }
    out
}

fn restore_rect(
    canvas: &mut [u8],
    canvas_width: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    saved: &[u8],
) {
    let row_bytes = width.saturating_mul(4);
    for row_idx in 0..height {
        let dst_start = y
            .saturating_add(row_idx)
            .saturating_mul(canvas_width)
            .saturating_add(x)
            .saturating_mul(4);
        let src_start = row_idx.saturating_mul(row_bytes);
        if let (Some(dst), Some(src)) = (
            canvas.get_mut(dst_start..dst_start.saturating_add(row_bytes)),
            saved.get(src_start..src_start.saturating_add(row_bytes)),
        ) {
            dst.copy_from_slice(src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1_u32, 0_u32);
        for &byte in data {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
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

    fn chunk(kind: [u8; 4], data: &[u8]) -> Result<Vec<u8>, CodecError> {
        let len = u32::try_from(data.len()).map_err(|_| CodecError::Invalid("chunk"))?;
        let mut out = Vec::new();
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc(&kind, data).to_be_bytes());
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn fctl(
        seq: u32,
        w: u32,
        h: u32,
        x: u32,
        y: u32,
        num: u16,
        den: u16,
        dispose: u8,
        blend: u8,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(26);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&x.to_be_bytes());
        out.extend_from_slice(&y.to_be_bytes());
        out.extend_from_slice(&num.to_be_bytes());
        out.extend_from_slice(&den.to_be_bytes());
        out.push(dispose);
        out.push(blend);
        out
    }

    #[test]
    fn decodes_two_frame_apng_with_dispose_and_blend() -> Result<(), CodecError> {
        let mut bytes = SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2_u32.to_be_bytes());
        ihdr.extend_from_slice(&1_u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend(chunk(*b"IHDR", &ihdr)?);
        let mut actl = Vec::new();
        actl.extend_from_slice(&2_u32.to_be_bytes());
        actl.extend_from_slice(&0_u32.to_be_bytes());
        bytes.extend(chunk(*b"acTL", &actl)?);
        // Frame 0: 2x1 solid red, delay 1/10s (100ms), dispose NONE, blend SOURCE.
        bytes.extend(chunk(
            *b"fcTL",
            &fctl(0, 2, 1, 0, 0, 1, 10, DISPOSE_NONE, BLEND_SOURCE),
        )?);
        let frame0 = stored_zlib(&[0, 255, 0, 0, 255, 255, 0, 0, 255])?;
        bytes.extend(chunk(*b"IDAT", &frame0)?);
        // Frame 1: 1x1 at x=1 semi-transparent blue over red, delay 2/0 (treated as 20ms).
        bytes.extend(chunk(
            *b"fcTL",
            &fctl(1, 1, 1, 1, 0, 2, 0, DISPOSE_BACKGROUND, BLEND_OVER),
        )?);
        let frame1 = stored_zlib(&[0, 0, 0, 255, 128])?;
        let mut fdat = 2_u32.to_be_bytes().to_vec();
        fdat.extend_from_slice(&frame1);
        bytes.extend(chunk(*b"fdAT", &fdat)?);
        bytes.extend(chunk(*b"IEND", b"")?);

        let anim = decode_apng(&bytes)?.ok_or(CodecError::Invalid("missing apng"))?;
        assert_eq!(anim.loop_count, LoopCount::Infinite);
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.frames[0].duration_ms, 100);
        assert_eq!(
            anim.frames[0].image.rgba(),
            &[255, 0, 0, 255, 255, 0, 0, 255]
        );
        assert_eq!(anim.frames[1].duration_ms, 20);
        assert_eq!(anim.frames[1].image.rgba()[0..4], [255, 0, 0, 255]);
        assert_eq!(anim.frames[1].image.rgba()[4], 127);
        assert_eq!(anim.frames[1].image.rgba()[6], 128);
        assert_eq!(anim.frames[1].image.rgba()[7], 255);
        Ok(())
    }

    #[test]
    fn skips_idat_when_first_frame_is_fdat() -> Result<(), CodecError> {
        let mut bytes = SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1_u32.to_be_bytes());
        ihdr.extend_from_slice(&1_u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend(chunk(*b"IHDR", &ihdr)?);
        let mut actl = Vec::new();
        actl.extend_from_slice(&1_u32.to_be_bytes());
        actl.extend_from_slice(&2_u32.to_be_bytes());
        bytes.extend(chunk(*b"acTL", &actl)?);
        // Default static image is red (not part of animation).
        bytes.extend(chunk(*b"IDAT", &stored_zlib(&[0, 255, 0, 0, 255])?)?);
        bytes.extend(chunk(
            *b"fcTL",
            &fctl(0, 1, 1, 0, 0, 5, 10, DISPOSE_NONE, BLEND_SOURCE),
        )?);
        // Split fdAT including zero-length chunk.
        let green = stored_zlib(&[0, 0, 255, 0, 255])?;
        let mut fdat0 = 1_u32.to_be_bytes().to_vec();
        fdat0.extend_from_slice(&green[..4]);
        let fdat_empty = 2_u32.to_be_bytes().to_vec();
        let mut fdat2 = 3_u32.to_be_bytes().to_vec();
        fdat2.extend_from_slice(&green[4..]);
        bytes.extend(chunk(*b"fdAT", &fdat0)?);
        bytes.extend(chunk(*b"fdAT", &fdat_empty)?);
        bytes.extend(chunk(*b"fdAT", &fdat2)?);
        bytes.extend(chunk(*b"IEND", b"")?);

        let anim = decode_apng(&bytes)?.ok_or(CodecError::Invalid("missing apng"))?;
        assert_eq!(anim.loop_count, LoopCount::Finite(2));
        assert_eq!(anim.frames.len(), 1);
        assert_eq!(anim.frames[0].duration_ms, 500);
        assert_eq!(anim.frames[0].image.rgba(), &[0, 255, 0, 255]);
        Ok(())
    }
}
