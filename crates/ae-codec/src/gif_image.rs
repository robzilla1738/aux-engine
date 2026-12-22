//! GIF first frame to straight RGBA8 through the pure-Rust `gif` crate.
//!
//! The logical-screen canvas starts fully transparent. The first frame is
//! placed at its descriptor offset and clipped to the canvas; its transparent
//! palette index becomes alpha 0. Later animation frames are never decoded.
//!
//! Spec: `GIF89a` §17-§23 (logical screen, image descriptor, color table, and
//! the graphic control extension transparency flag).

use std::num::NonZeroU64;

use gif::{ColorOutput, DecodeOptions, DisposalMethod, MemoryLimit, Repeat};

use crate::animation::{
    AnimatedImage, AnimationFrame, LoopCount, check_animation_budget, clear_rect,
};
use crate::error::CodecError;
use crate::png::{Image, MAX_IMAGE_BYTES};

/// Decodes the first frame of a GIF file into straight RGBA8.
pub(crate) fn decode_gif(input: &[u8]) -> Result<Image, CodecError> {
    decode_gif_inner(input, true)
}

/// Decodes all frames of an animated GIF (or a single-frame GIF) composited
/// onto the logical screen canvas with `GIF89a` §23 disposal modes.
pub(crate) fn decode_gif_animation(input: &[u8]) -> Result<AnimatedImage, CodecError> {
    decode_gif_animation_inner(input, true)
}

#[allow(clippy::too_many_lines)]
fn decode_gif_animation_inner(
    input: &[u8],
    allow_default_palette_retry: bool,
) -> Result<AnimatedImage, CodecError> {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::Indexed);
    let limit =
        NonZeroU64::new(MAX_IMAGE_BYTES as u64).ok_or(CodecError::Invalid("memory limit"))?;
    options.set_memory_limit(MemoryLimit::Bytes(limit));
    let mut decoder = options
        .read_info(input)
        .map_err(|error| map_error(&error))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    let rgba_len = Image::checked_rgba_len(width, height)?;
    let canvas_width = usize::try_from(width).map_err(|_| CodecError::OversizedImage)?;
    let canvas_height = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
    let missing_global_palette = decoder.global_palette().is_none();
    let global_palette = decoder.global_palette().unwrap_or(&[]).to_vec();

    let mut canvas = Vec::new();
    canvas
        .try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    canvas.resize(rgba_len, 0);

    let mut frames = Vec::new();
    let mut accumulated_bytes = 0_usize;
    let mut loop_count = LoopCount::Finite(1);

    loop {
        let frame_data = match decoder.read_next_frame() {
            Ok(Some(frame)) => (
                frame.width,
                frame.height,
                frame.left,
                frame.top,
                frame.transparent,
                frame.delay,
                frame.dispose,
                frame.palette.clone(),
                frame.buffer.to_vec(),
            ),
            Ok(None) => break,
            Err(gif::DecodingError::Format(_))
                if frames.is_empty()
                    && allow_default_palette_retry
                    && missing_global_palette
                    && has_no_global_color_table(input) =>
            {
                let patched = patch_default_black_palette(input)?;
                return decode_gif_animation_inner(&patched, false);
            }
            Err(gif::DecodingError::LzwError(_)) if allow_default_palette_retry => {
                return decode_gif_animation_lenient(input);
            }
            Err(error) => return Err(map_error(&error)),
        };
        let (fw, fh, left, top, transparent, delay, dispose, local_palette, indices) = frame_data;
        if fw == 0 || fh == 0 {
            return Err(CodecError::Malformed("gif frame"));
        }
        let expected = usize::from(fw) * usize::from(fh);
        if indices.len() != expected {
            return Err(CodecError::Malformed("gif frame buffer"));
        }
        accumulated_bytes = check_animation_budget(accumulated_bytes, frames.len(), rgba_len)?;

        // Spec: GIF89a §23 — the first frame has no previous canvas to restore.
        let effective_dispose = if frames.is_empty() && dispose == DisposalMethod::Previous {
            DisposalMethod::Background
        } else {
            dispose
        };
        let previous = if effective_dispose == DisposalMethod::Previous {
            Some(canvas.clone())
        } else {
            None
        };

        let palette = local_palette.as_deref().unwrap_or(&global_palette);
        blit_indexed_frame(
            &mut canvas,
            canvas_width,
            canvas_height,
            &indices,
            usize::from(fw),
            usize::from(left),
            usize::from(top),
            transparent,
            palette,
        )?;
        loop_count = match decoder.repeat() {
            Repeat::Infinite => LoopCount::Infinite,
            Repeat::Finite(0) => LoopCount::Finite(1),
            Repeat::Finite(n) => LoopCount::Finite(u32::from(n).saturating_add(1)),
        };
        frames.push(AnimationFrame {
            image: Image::from_rgba(width, height, canvas.clone())?,
            duration_ms: u32::from(delay).saturating_mul(10),
        });

        match effective_dispose {
            DisposalMethod::Any | DisposalMethod::Keep => {}
            DisposalMethod::Background => clear_rect(
                &mut canvas,
                canvas_width,
                canvas_height,
                usize::from(left),
                usize::from(top),
                usize::from(fw),
                usize::from(fh),
            ),
            DisposalMethod::Previous => {
                if let Some(saved) = previous {
                    canvas = saved;
                }
            }
        }
    }

    if frames.is_empty() {
        return Err(CodecError::Malformed("gif frame"));
    }
    Ok(AnimatedImage {
        width,
        height,
        loop_count,
        frames,
    })
}

fn patch_default_black_palette(input: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut patched = Vec::new();
    patched
        .try_reserve_exact(input.len().saturating_add(6))
        .map_err(|_| CodecError::OversizedImage)?;
    patched.extend_from_slice(&input[..13]);
    patched[10] = (patched[10] & !0x07) | 0x80;
    patched.extend_from_slice(&[0; 6]);
    patched.extend_from_slice(&input[13..]);
    Ok(patched)
}

/// Browser-compatible `GIF89a` animation decoder used when the `gif` crate
/// rejects a trailing invalid LZW code emitted after a frame's pixels are
/// already complete (as in WPT `/gif/reset-no-gce.gif`).
///
/// Spec: `GIF89a` §17–§23 (resets Graphic Control Extension state after each
/// image descriptor so frames without a GCE have no transparent index).
#[allow(clippy::too_many_lines)]
fn decode_gif_animation_lenient(input: &[u8]) -> Result<AnimatedImage, CodecError> {
    if input.len() < 13 || (!input.starts_with(b"GIF87a") && !input.starts_with(b"GIF89a")) {
        return Err(CodecError::Malformed("gif header"));
    }
    let width = u32::from(u16::from_le_bytes([input[6], input[7]]));
    let height = u32::from(u16::from_le_bytes([input[8], input[9]]));
    let rgba_len = Image::checked_rgba_len(width, height)?;
    let canvas_width = usize::try_from(width).map_err(|_| CodecError::OversizedImage)?;
    let canvas_height = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
    let packed = input[10];
    let mut pos = 13_usize;
    let global_palette = if packed & 0x80 != 0 {
        let count = 1_usize << ((packed & 0x07) + 1);
        let len = count * 3;
        let end = pos.checked_add(len).ok_or(CodecError::Truncated)?;
        let pal = input.get(pos..end).ok_or(CodecError::Truncated)?.to_vec();
        pos = end;
        pal
    } else {
        Vec::new()
    };

    let mut canvas = Vec::new();
    canvas
        .try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    canvas.resize(rgba_len, 0);

    let mut frames = Vec::new();
    let mut accumulated_bytes = 0_usize;
    let mut loop_count = LoopCount::Finite(1);
    let mut gce_delay_cs = 0_u16;
    let mut gce_transparent: Option<u8> = None;
    let mut gce_dispose = 0_u8;

    while let Some(&block) = input.get(pos) {
        pos += 1;
        match block {
            0x21 => {
                let Some(&label) = input.get(pos) else {
                    break;
                };
                pos += 1;
                if label == 0xF9 {
                    let sub = read_gif_sub_blocks(input, &mut pos)?;
                    if sub.len() >= 4 {
                        let flags = sub[0];
                        gce_dispose = (flags >> 2) & 0x07;
                        gce_delay_cs = u16::from_le_bytes([sub[1], sub[2]]);
                        gce_transparent = (flags & 1 != 0).then_some(sub[3]);
                    }
                } else if label == 0xFF {
                    let sub = read_gif_sub_blocks(input, &mut pos)?;
                    if sub.len() >= 14
                        && (sub.starts_with(b"NETSCAPE2.0") || sub.starts_with(b"ANIMEXTS1.0"))
                        && sub[11] == 1
                    {
                        let n = u16::from_le_bytes([sub[12], sub[13]]);
                        loop_count = if n == 0 {
                            LoopCount::Infinite
                        } else {
                            LoopCount::Finite(u32::from(n).saturating_add(1))
                        };
                    }
                } else {
                    let _ = read_gif_sub_blocks(input, &mut pos)?;
                }
            }
            0x2C => {
                let desc = input
                    .get(pos..pos.saturating_add(9))
                    .ok_or(CodecError::Truncated)?;
                pos += 9;
                let left = usize::from(u16::from_le_bytes([desc[0], desc[1]]));
                let top = usize::from(u16::from_le_bytes([desc[2], desc[3]]));
                let fw = usize::from(u16::from_le_bytes([desc[4], desc[5]]));
                let fh = usize::from(u16::from_le_bytes([desc[6], desc[7]]));
                let img_packed = desc[8];
                if fw == 0 || fh == 0 {
                    return Err(CodecError::Malformed("gif frame"));
                }
                let local_palette = if img_packed & 0x80 != 0 {
                    let count = 1_usize << ((img_packed & 0x07) + 1);
                    let len = count * 3;
                    let end = pos.checked_add(len).ok_or(CodecError::Truncated)?;
                    let pal = input.get(pos..end).ok_or(CodecError::Truncated)?.to_vec();
                    pos = end;
                    Some(pal)
                } else {
                    None
                };
                let min_code_size = *input.get(pos).ok_or(CodecError::Truncated)?;
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    return Err(CodecError::Malformed("gif lzw code size"));
                }
                let lzw_bytes = read_gif_sub_blocks(input, &mut pos)?;
                let pixel_count = fw.checked_mul(fh).ok_or(CodecError::OversizedImage)?;
                if pixel_count > MAX_IMAGE_BYTES {
                    return Err(CodecError::OversizedImage);
                }
                let mut indices = decode_gif_lzw(&lzw_bytes, min_code_size, pixel_count)?;
                if img_packed & 0x40 != 0 {
                    indices = deinterlace_gif(&indices, fw, fh);
                }
                accumulated_bytes =
                    check_animation_budget(accumulated_bytes, frames.len(), rgba_len)?;
                let dispose = if frames.is_empty() && gce_dispose == 3 {
                    2
                } else {
                    gce_dispose
                };
                let previous = (dispose == 3).then(|| canvas.clone());
                let palette = local_palette.as_deref().unwrap_or(&global_palette);
                blit_indexed_frame(
                    &mut canvas,
                    canvas_width,
                    canvas_height,
                    &indices,
                    fw,
                    left,
                    top,
                    gce_transparent,
                    palette,
                )?;
                frames.push(AnimationFrame {
                    image: Image::from_rgba(width, height, canvas.clone())?,
                    duration_ms: u32::from(gce_delay_cs).saturating_mul(10),
                });
                match dispose {
                    2 => clear_rect(&mut canvas, canvas_width, canvas_height, left, top, fw, fh),
                    3 => {
                        if let Some(saved) = previous {
                            canvas = saved;
                        }
                    }
                    _ => {}
                }
                // Reset GCE state for the next frame per GIF89a §23.
                gce_delay_cs = 0;
                gce_transparent = None;
                gce_dispose = 0;
            }
            _ => break,
        }
    }
    if frames.is_empty() {
        return Err(CodecError::Malformed("gif frame"));
    }
    Ok(AnimatedImage {
        width,
        height,
        loop_count,
        frames,
    })
}

fn read_gif_sub_blocks(input: &[u8], pos: &mut usize) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    while let Some(&len) = input.get(*pos) {
        *pos += 1;
        if len == 0 {
            return Ok(out);
        }
        let end = pos
            .checked_add(usize::from(len))
            .ok_or(CodecError::Truncated)?;
        let chunk = input.get(*pos..end).ok_or(CodecError::Truncated)?;
        if out
            .len()
            .checked_add(chunk.len())
            .ok_or(CodecError::OversizedChunk)?
            > MAX_IMAGE_BYTES
        {
            return Err(CodecError::OversizedChunk);
        }
        out.extend_from_slice(chunk);
        *pos = end;
    }
    Err(CodecError::Truncated)
}

fn decode_gif_lzw(data: &[u8], min_code_size: u8, expected: usize) -> Result<Vec<u8>, CodecError> {
    let clear = 1_usize << min_code_size;
    let eoi = clear + 1;
    let mut code_size = usize::from(min_code_size) + 1;
    let mut dict: Vec<Vec<u8>> = (0..clear)
        .map(|i| vec![u8::try_from(i).unwrap_or(0)])
        .collect();
    dict.push(Vec::new()); // clear
    dict.push(Vec::new()); // eoi
    let mut prev: Option<Vec<u8>> = None;
    let mut out = Vec::with_capacity(expected.min(64 * 1024));
    let mut bit_buf = 0_u64;
    let mut bit_len = 0_usize;
    let mut idx = 0_usize;

    while out.len() < expected {
        while bit_len < code_size {
            let Some(&byte) = data.get(idx) else {
                break;
            };
            idx += 1;
            bit_buf |= u64::from(byte) << bit_len;
            bit_len += 8;
        }
        if bit_len < code_size {
            break;
        }
        let mask = (1_u64 << code_size) - 1;
        let code = usize::try_from(bit_buf & mask).unwrap_or(usize::MAX);
        bit_buf >>= code_size;
        bit_len -= code_size;

        if code == clear {
            code_size = usize::from(min_code_size) + 1;
            dict.truncate(eoi + 1);
            prev = None;
            continue;
        }
        if code == eoi {
            break;
        }
        let entry = if code < dict.len() {
            dict[code].clone()
        } else if code == dict.len()
            && let Some(prev_entry) = &prev
            && let Some(&first) = prev_entry.first()
        {
            let mut next = prev_entry.clone();
            next.push(first);
            next
        } else {
            return Err(CodecError::Malformed("gif lzw"));
        };
        let remaining = expected - out.len();
        out.extend_from_slice(&entry[..entry.len().min(remaining)]);
        if let Some(prev_entry) = prev
            && dict.len() < 4096
            && let Some(&first) = entry.first()
        {
            let mut combined = prev_entry;
            combined.push(first);
            dict.push(combined);
            if dict.len() == (1_usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        prev = Some(entry);
    }
    if out.len() < expected {
        out.resize(expected, 0);
    }
    Ok(out)
}

fn deinterlace_gif(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut dst = vec![0_u8; src.len()];
    let mut src_row = 0_usize;
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < height {
            let from = src_row * width;
            let to = y * width;
            if let (Some(s), Some(d)) = (src.get(from..from + width), dst.get_mut(to..to + width)) {
                d.copy_from_slice(s);
            }
            src_row += 1;
            y += step;
        }
    }
    dst
}

#[allow(clippy::too_many_arguments)]
fn blit_indexed_frame(
    canvas: &mut [u8],
    canvas_width: usize,
    canvas_height: usize,
    indices: &[u8],
    stride: usize,
    left: usize,
    top: usize,
    transparent: Option<u8>,
    palette: &[u8],
) -> Result<(), CodecError> {
    let colors = palette.as_chunks::<3>().0;
    for (row_index, row) in indices.chunks_exact(stride).enumerate() {
        let canvas_y = top + row_index;
        if canvas_y >= canvas_height {
            break;
        }
        for (column, &index) in row.iter().enumerate() {
            if transparent == Some(index) {
                continue;
            }
            let canvas_x = left + column;
            if canvas_x >= canvas_width {
                break;
            }
            // GIF leaves out-of-range palette indices undefined; browsers show
            // them as opaque black.
            let color = colors.get(usize::from(index)).copied().unwrap_or([0, 0, 0]);
            let offset = (canvas_y * canvas_width + canvas_x) * 4;
            let slot = canvas
                .get_mut(offset..offset + 4)
                .ok_or(CodecError::Malformed("gif canvas"))?;
            slot.copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    Ok(())
}

fn decode_gif_inner(input: &[u8], allow_default_palette_retry: bool) -> Result<Image, CodecError> {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::Indexed);
    let limit =
        NonZeroU64::new(MAX_IMAGE_BYTES as u64).ok_or(CodecError::Invalid("memory limit"))?;
    options.set_memory_limit(MemoryLimit::Bytes(limit));
    let mut decoder = options
        .read_info(input)
        .map_err(|error| map_error(&error))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    let rgba_len = Image::checked_rgba_len(width, height)?;
    let missing_global_palette = decoder.global_palette().is_none();
    let (frame_width, left, top, transparent, local_palette, indices) = {
        let frame = match decoder.read_next_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => return Err(CodecError::Malformed("gif frame")),
            Err(gif::DecodingError::Format(_))
                if allow_default_palette_retry
                    && missing_global_palette
                    && has_no_global_color_table(input) =>
            {
                // Spec: GIF89a §18/§20/§23. Both global and local color tables
                // are optional; browsers decode palette-less frames (such as
                // 1x1 transparent GIF89a placeholders) using a default black
                // palette while still honoring the graphic-control transparency
                // index. The `gif` crate rejects frames without any color
                // table, so supply a minimal 2-entry black global color table
                // (6 bytes after the 13-byte header; GIF has no absolute byte
                // offsets) and retry once.
                let patched = patch_default_black_palette(input)?;
                return decode_gif_inner(&patched, false);
            }
            Err(gif::DecodingError::LzwError(_)) if allow_default_palette_retry => {
                return decode_gif_animation_lenient(input)?
                    .frames
                    .into_iter()
                    .next()
                    .map(|frame| frame.image)
                    .ok_or(CodecError::Malformed("gif frame"));
            }
            Err(error) => return Err(map_error(&error)),
        };
        if frame.width == 0 || frame.height == 0 {
            return Err(CodecError::Malformed("gif frame"));
        }
        let expected = usize::from(frame.width) * usize::from(frame.height);
        if frame.buffer.len() != expected {
            return Err(CodecError::Malformed("gif frame buffer"));
        }
        (
            frame.width,
            frame.left,
            frame.top,
            frame.transparent,
            frame.palette.clone(),
            frame.buffer.to_vec(),
        )
    };
    // Spec: GIF89a §18/§20-§21. Prefer the frame's local color table when
    // present, then fall back to the global color table.
    let palette = match local_palette {
        Some(local) => local,
        None => decoder.palette().unwrap_or(&[]).to_vec(),
    };
    let canvas_width = usize::try_from(width).map_err(|_| CodecError::OversizedImage)?;
    let canvas_height = usize::try_from(height).map_err(|_| CodecError::OversizedImage)?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    rgba.resize(rgba_len, 0);
    blit_indexed_frame(
        &mut rgba,
        canvas_width,
        canvas_height,
        &indices,
        usize::from(frame_width),
        usize::from(left),
        usize::from(top),
        transparent,
        &palette,
    )?;
    Image::from_rgba(width, height, rgba)
}

fn has_no_global_color_table(input: &[u8]) -> bool {
    input.len() >= 13
        && (input.starts_with(b"GIF87a") || input.starts_with(b"GIF89a"))
        && (input[10] & 0x80) == 0
}

fn map_error(error: &gif::DecodingError) -> CodecError {
    match error {
        gif::DecodingError::UnexpectedEof | gif::DecodingError::EndCodeNotFound => {
            CodecError::Truncated
        }
        gif::DecodingError::OutOfMemory | gif::DecodingError::MemoryLimit => {
            CodecError::OversizedImage
        }
        _ => CodecError::Malformed("gif"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_canvas_before_allocating() {
        let mut gif = b"GIF89a".to_vec();
        // 65535x65535 logical screen without a global color table.
        gif.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0]);
        // 1x1 image descriptor: the decoder reports the header before pixels.
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        assert_eq!(decode_gif(&gif), Err(CodecError::OversizedImage));
    }

    #[test]
    fn places_only_the_first_frame_on_a_transparent_canvas()
    -> Result<(), Box<dyn std::error::Error>> {
        let palette = [0, 0, 0, 255, 0, 0, 0, 0, 255];
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette)?;
            encoder.write_frame(&gif::Frame {
                width: 2,
                height: 2,
                left: 1,
                top: 1,
                transparent: Some(0),
                buffer: vec![0, 1, 2, 2].into(),
                ..gif::Frame::default()
            })?;
            encoder.write_frame(&gif::Frame {
                width: 4,
                height: 4,
                buffer: vec![1; 16].into(),
                ..gif::Frame::default()
            })?;
        }
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (4, 4));
        let mut expected = vec![0_u8; 4 * 4 * 4];
        for (x, y, color) in [
            (2_usize, 1_usize, [255, 0, 0, 255]),
            (1, 2, [0, 0, 255, 255]),
            (2, 2, [0, 0, 255, 255]),
        ] {
            let offset = (y * 4 + x) * 4;
            expected[offset..offset + 4].copy_from_slice(&color);
        }
        assert_eq!(image.rgba(), expected);
        Ok(())
    }

    #[test]
    fn decodes_paletteless_transparent_gif89a_placeholder() -> Result<(), Box<dyn std::error::Error>>
    {
        // Spec: GIF89a §18/§23 — a 1x1 transparent GIF89a with neither a
        // global nor a local color table is valid and decodes to [0, 0, 0, 0].
        let bytes: [u8; 37] = [
            71, 73, 70, 56, 57, 97, 1, 0, 1, 0, 112, 0, 0, 33, 249, 4, 1, 0, 0, 0, 0, 44, 0, 0, 0,
            0, 1, 0, 1, 0, 0, 2, 2, 68, 1, 0, 59,
        ];
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (1, 1));
        assert_eq!(image.rgba(), &[0, 0, 0, 0]);
        Ok(())
    }

    #[test]
    fn decodes_animated_gif_with_disposal_and_repeat() -> Result<(), Box<dyn std::error::Error>> {
        let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0];
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 2, 1, &palette)?;
            encoder.set_repeat(gif::Repeat::Infinite)?;
            encoder.write_frame(&gif::Frame {
                width: 2,
                height: 1,
                delay: 10,
                dispose: DisposalMethod::Keep,
                buffer: vec![1, 1].into(),
                ..gif::Frame::default()
            })?;
            encoder.write_frame(&gif::Frame {
                width: 1,
                height: 1,
                left: 1,
                delay: 20,
                dispose: DisposalMethod::Background,
                buffer: vec![2].into(),
                ..gif::Frame::default()
            })?;
            encoder.write_frame(&gif::Frame {
                width: 1,
                height: 1,
                left: 0,
                delay: 5,
                dispose: DisposalMethod::Previous,
                buffer: vec![2].into(),
                ..gif::Frame::default()
            })?;
        }
        let anim = decode_gif_animation(&bytes)?;
        assert_eq!(anim.loop_count, LoopCount::Infinite);
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.frames[0].duration_ms, 100);
        assert_eq!(
            anim.frames[0].image.rgba(),
            &[255, 0, 0, 255, 255, 0, 0, 255]
        );
        assert_eq!(anim.frames[1].duration_ms, 200);
        assert_eq!(
            anim.frames[1].image.rgba(),
            &[255, 0, 0, 255, 0, 255, 0, 255]
        );
        // Frame 2 cleared (1,0) to transparent after display, then frame 3 painted (0,0) green.
        assert_eq!(anim.frames[2].duration_ms, 50);
        assert_eq!(anim.frames[2].image.rgba(), &[0, 255, 0, 255, 0, 0, 0, 0]);
        Ok(())
    }

    #[test]
    fn decodes_frame_with_local_color_table_and_no_global_palette()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 2, 1, &[])?;
            encoder.write_frame(&gif::Frame {
                width: 2,
                height: 1,
                palette: Some(vec![10, 20, 30, 40, 50, 60]),
                buffer: vec![0, 1].into(),
                ..gif::Frame::default()
            })?;
        }
        let image = decode_gif(&bytes)?;
        assert_eq!((image.width(), image.height()), (2, 1));
        assert_eq!(image.rgba(), &[10, 20, 30, 255, 40, 50, 60, 255]);
        Ok(())
    }
}
