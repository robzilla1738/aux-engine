use super::SrgbBlender;
use super::SrgbSpriteSurface;
use super::layer::LayerSurface;
use super::layer::transparent;
use crate::RasterError;
use crate::color::LinearColor;
use crate::color::PremulLinearColor;
use crate::color::quantize_u8;
use crate::geometry::Rect;
use crate::geometry::exact_u32_to_f32;
use crate::scene::Image;
#[inline]
fn blend_srgb_straight(sr: f32, sg: f32, sb: f32, src_a: f32, dst: [f32; 4]) -> [f32; 4] {
    if src_a <= 0.0 {
        return dst;
    }
    if src_a >= 1.0 || dst[3] <= 0.0 {
        return [sr, sg, sb, src_a.clamp(0.0, 1.0)];
    }
    if dst[3] >= 1.0 {
        let inv_a = 1.0 - src_a;
        return [
            sr * src_a + dst[0] * inv_a,
            sg * src_a + dst[1] * inv_a,
            sb * src_a + dst[2] * inv_a,
            1.0,
        ];
    }
    let dst_weight = dst[3] * (1.0 - src_a);
    let out_a = src_a + dst_weight;
    if out_a <= 0.0 {
        return [0.0; 4];
    }
    let inv_out_a = 1.0 / out_a;
    [
        (sr * src_a + dst[0] * dst_weight) * inv_out_a,
        (sg * src_a + dst[1] * dst_weight) * inv_out_a,
        (sb * src_a + dst[2] * dst_weight) * inv_out_a,
        out_a,
    ]
}

/// Precomputed exact sRGB transition thresholds for the monotonic composition
/// `quantize_srgb_u8_with_tables(srgb_decode_with_lut(v))`. Fits in 1 KiB of L1
/// cache and eliminates per-pixel `sqrt` + 4097-entry LUT lookups while
/// remaining bit-for-bit identical across all `f32` values in `[0, 1]`.
pub(super) fn srgb_roundtrip_thresholds() -> &'static [f32; 255] {
    static THRESHOLDS: std::sync::OnceLock<[f32; 255]> = std::sync::OnceLock::new();
    THRESHOLDS.get_or_init(|| {
        let dec_lut = crate::color::srgb_decode_lut();
        let tables = crate::color::srgb_quantize_tables();
        std::array::from_fn(|k| {
            let k_u8 = u8::try_from(k).unwrap_or(254);
            let mut lo = (f32::from(k_u8) / 255.0).to_bits();
            let mut hi = (f32::from(k_u8.saturating_add(1)) / 255.0).to_bits();
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let q = crate::color::quantize_srgb_u8_with_tables(
                    crate::color::srgb_decode_with_lut(f32::from_bits(mid), dec_lut),
                    tables,
                );
                if q > k_u8 {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            f32::from_bits(lo)
        })
    })
}

#[inline]
pub(super) fn quantize_srgb_roundtrip(v: f32, thresholds: &[f32; 255]) -> u8 {
    if v <= 0.0 || v.is_nan() {
        return 0;
    }
    if v >= 1.0 {
        return 255;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let k = (v * 255.0) as usize;
    if k >= 255 {
        return 255;
    }
    #[allow(clippy::cast_possible_truncation)]
    let base = k as u8;
    base + u8::from(v >= thresholds[k])
}

#[inline]
fn quantize_srgb_fast(srgb: [f32; 4]) -> [u8; 4] {
    if srgb[3] <= 0.0 {
        return [0, 0, 0, 0];
    }
    [
        quantize_u8(srgb[0]),
        quantize_u8(srgb[1]),
        quantize_u8(srgb[2]),
        quantize_u8(srgb[3]),
    ]
}

#[inline]
fn quantize_srgb_exact(srgb: [f32; 4], thresholds: &[f32; 255]) -> [u8; 4] {
    if srgb[3] <= 0.0 {
        return [0, 0, 0, 0];
    }
    [
        quantize_srgb_roundtrip(srgb[0], thresholds),
        quantize_srgb_roundtrip(srgb[1], thresholds),
        quantize_srgb_roundtrip(srgb[2], thresholds),
        quantize_u8(srgb[3]),
    ]
}

#[inline]
fn lerp_two_premul_srgb(p0: [f32; 4], p1: [f32; 4], w0: f32, w1: f32) -> ([f32; 3], f32) {
    let a0 = p0[3];
    let a1 = p1[3];
    if a0 >= 1.0 && a1 >= 1.0 {
        return (
            [
                p0[0] * w0 + p1[0] * w1,
                p0[1] * w0 + p1[1] * w1,
                p0[2] * w0 + p1[2] * w1,
            ],
            1.0,
        );
    }
    let wa0 = a0 * w0;
    let wa1 = a1 * w1;
    let pa = wa0 + wa1;
    if pa <= 0.0 {
        return ([0.0; 3], 0.0);
    }
    let inv_pa = 1.0 / pa;
    (
        [
            (p0[0] * wa0 + p1[0] * wa1) * inv_pa,
            (p0[1] * wa0 + p1[1] * wa1) * inv_pa,
            (p0[2] * wa0 + p1[2] * wa1) * inv_pa,
        ],
        pa,
    )
}

#[inline]
fn clamped_sprite_x_span(ox0: u32, ox1: u32, ix: i32, sw: usize) -> Option<(usize, usize, usize)> {
    let x_start_i = i32::try_from(ox0).unwrap_or(i32::MAX).max(ix);
    let x_end_i = i32::try_from(ox1)
        .unwrap_or(i32::MAX)
        .min(ix.saturating_add(i32::try_from(sw).unwrap_or(i32::MAX)));
    if x_end_i <= x_start_i {
        return None;
    }
    let vx0 = usize::try_from(x_start_i).ok()?;
    let sx0 = usize::try_from(x_start_i - ix).ok()?;
    let len = usize::try_from(x_end_i - x_start_i).ok()?;
    Some((vx0, sx0, len))
}

#[inline]
fn write_blended_pixel(
    dst_px: &mut [u8; 4],
    rgb: [f32; 3],
    eff_a: f32,
    bp: [f32; 4],
    fp: [f32; 4],
) {
    if fp[3] >= 1.0 {
        return;
    }
    let mid = blend_srgb_straight(rgb[0], rgb[1], rgb[2], eff_a, bp);
    let out = if fp[3] > 0.0 {
        blend_srgb_straight(fp[0], fp[1], fp[2], fp[3], mid)
    } else {
        mid
    };
    *dst_px = quantize_srgb_fast(out);
}

#[allow(clippy::too_many_arguments)]
fn composite_sprite_exact_int(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    sprite: &SrgbSpriteSurface,
    origin_i: (i32, i32),
    opacity: f32,
    bounds: (u32, u32, u32, u32),
    thresholds: &[f32; 255],
) {
    let (ox0, oy0, ox1, oy1) = bounds;
    let (ix, iy) = origin_i;
    let (bg_x, bg_y) = bg_origin;
    let sw = sprite.width as usize;
    let sh = sprite.height as usize;
    let bg_w = bg.width as usize;
    let dst_w = dst.width as usize;
    let Some((vx0, sx0, span_len)) = clamped_sprite_x_span(ox0, ox1, ix, sw) else {
        return;
    };
    let bx0 = vx0 - (bg_x as usize);
    let mut last_no_fg: Option<([u32; 4], [u32; 4])> = None;
    let mut last_no_fg_rgba = [0_u8; 4];

    for vy in oy0..oy1 {
        let Ok(sy) = usize::try_from(i32::try_from(vy).unwrap_or(i32::MAX) - iy) else {
            continue;
        };
        if sy >= sh {
            continue;
        }
        let bg_row_idx = (vy - bg_y) as usize;
        let sp_slice = &sprite.srgb[sy * sw + sx0..sy * sw + sx0 + span_len];
        let sp_rgba_slice = &sprite.rgba[(sy * sw + sx0) * 4..(sy * sw + sx0 + span_len) * 4];
        let bg_slice = &bg.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len];
        let dst_row_chunks = &mut dst.pixels
            [(vy as usize) * dst_w * 4 + vx0 * 4..(vy as usize) * dst_w * 4 + (vx0 + span_len) * 4]
            .as_chunks_mut::<4>()
            .0;
        let fg_slice = fg
            .map(|f| &f.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len])
            .filter(|row| row.iter().any(|p| p[3] > 0.0));

        if let Some(fg_row) = fg_slice {
            for (i, ((&sp, &bp), (&fp, dst_px))) in sp_slice
                .iter()
                .zip(bg_slice)
                .zip(fg_row.iter().zip(dst_row_chunks.iter_mut()))
                .enumerate()
            {
                if sp[3] <= 0.0 || fp[3] >= 1.0 {
                    continue;
                }
                let eff_a = (sp[3] * opacity).clamp(0.0, 1.0);
                if fp[3] <= 0.0 && eff_a >= 1.0 {
                    let sp_b = i * 4;
                    dst_px.copy_from_slice(&sp_rgba_slice[sp_b..sp_b + 4]);
                } else {
                    let mid = blend_srgb_straight(sp[0], sp[1], sp[2], eff_a, bp);
                    let final_srgb = if fp[3] > 0.0 {
                        blend_srgb_straight(fp[0], fp[1], fp[2], fp[3], mid)
                    } else {
                        mid
                    };
                    *dst_px = quantize_srgb_exact(final_srgb, thresholds);
                }
            }
        } else {
            for (i, ((&sp, &bp), dst_px)) in sp_slice
                .iter()
                .zip(bg_slice)
                .zip(dst_row_chunks.iter_mut())
                .enumerate()
            {
                if sp[3] <= 0.0 {
                    continue;
                }
                let eff_a = (sp[3] * opacity).clamp(0.0, 1.0);
                if eff_a >= 1.0 {
                    let sp_b = i * 4;
                    dst_px.copy_from_slice(&sp_rgba_slice[sp_b..sp_b + 4]);
                } else {
                    let key = (
                        [
                            sp[0].to_bits(),
                            sp[1].to_bits(),
                            sp[2].to_bits(),
                            sp[3].to_bits(),
                        ],
                        [
                            bp[0].to_bits(),
                            bp[1].to_bits(),
                            bp[2].to_bits(),
                            bp[3].to_bits(),
                        ],
                    );
                    let out = if last_no_fg == Some(key) {
                        last_no_fg_rgba
                    } else {
                        let q = quantize_srgb_exact(
                            blend_srgb_straight(sp[0], sp[1], sp[2], eff_a, bp),
                            thresholds,
                        );
                        last_no_fg = Some(key);
                        last_no_fg_rgba = q;
                        q
                    };
                    *dst_px = out;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_sprite_vertical_lerp(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    sprite: &SrgbSpriteSurface,
    ix: i32,
    orig_y: f32,
    opacity: f32,
    bounds: (u32, u32, u32, u32),
) {
    let (ox0, oy0, ox1, oy1) = bounds;
    let (bg_x, bg_y) = bg_origin;
    let sw = sprite.width as usize;
    let sh = sprite.height as usize;
    let bg_w = bg.width as usize;
    let dst_w = dst.width as usize;
    let Some((vx0, sx0, span_len)) = clamped_sprite_x_span(ox0, ox1, ix, sw) else {
        return;
    };
    let bx0 = vx0 - (bg_x as usize);
    let neg_y = -orig_y;
    let neg_y_floor = neg_y.floor();
    #[allow(clippy::cast_possible_truncation)]
    let base_y = neg_y_floor as i32;
    let ty = neg_y - neg_y_floor;
    let wy0 = 1.0 - ty;
    let wy1 = ty;

    for vy in oy0..oy1 {
        let y0 = i32::try_from(vy).unwrap_or(i32::MAX).saturating_add(base_y);
        let row0 = usize::try_from(y0)
            .ok()
            .filter(|&r| r < sh)
            .map(|r| &sprite.srgb[r * sw + sx0..r * sw + sx0 + span_len]);
        let row1 = usize::try_from(y0.saturating_add(1))
            .ok()
            .filter(|&r| r < sh)
            .map(|r| &sprite.srgb[r * sw + sx0..r * sw + sx0 + span_len]);
        if row0.is_none() && row1.is_none() {
            continue;
        }
        let bg_row_idx = (vy - bg_y) as usize;
        let bg_slice = &bg.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len];
        let dst_chunks = &mut dst.pixels
            [(vy as usize) * dst_w * 4 + vx0 * 4..(vy as usize) * dst_w * 4 + (vx0 + span_len) * 4]
            .as_chunks_mut::<4>()
            .0;
        let fg_slice = fg
            .map(|f| &f.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len])
            .filter(|row| row.iter().any(|p| p[3] > 0.0));

        match (row0, row1, fg_slice) {
            (Some(r0), Some(r1), None) => {
                for (((&p0, &p1), &bp), dst_px) in
                    r0.iter().zip(r1).zip(bg_slice).zip(dst_chunks.iter_mut())
                {
                    if p0[3] <= 0.0 && p1[3] <= 0.0 {
                        continue;
                    }
                    let (rgb, pa) = lerp_two_premul_srgb(p0, p1, wy0, wy1);
                    if pa <= 0.0 {
                        continue;
                    }
                    let eff_a = (pa * opacity).clamp(0.0, 1.0);
                    *dst_px =
                        quantize_srgb_fast(blend_srgb_straight(rgb[0], rgb[1], rgb[2], eff_a, bp));
                }
            }
            (Some(r0), Some(r1), Some(fg_row)) => {
                for ((((&p0, &p1), &bp), &fp), dst_px) in r0
                    .iter()
                    .zip(r1)
                    .zip(bg_slice)
                    .zip(fg_row)
                    .zip(dst_chunks.iter_mut())
                {
                    if (p0[3] <= 0.0 && p1[3] <= 0.0) || fp[3] >= 1.0 {
                        continue;
                    }
                    let (rgb, pa) = lerp_two_premul_srgb(p0, p1, wy0, wy1);
                    if pa <= 0.0 {
                        continue;
                    }
                    let eff_a = (pa * opacity).clamp(0.0, 1.0);
                    write_blended_pixel(dst_px, rgb, eff_a, bp, fp);
                }
            }
            _ => {
                for i in 0..span_len {
                    let p0 = row0.map_or([0.0; 4], |r| r[i]);
                    let p1 = row1.map_or([0.0; 4], |r| r[i]);
                    if p0[3] <= 0.0 && p1[3] <= 0.0 {
                        continue;
                    }
                    let (rgb, pa) = lerp_two_premul_srgb(p0, p1, wy0, wy1);
                    if pa <= 0.0 {
                        continue;
                    }
                    let eff_a = (pa * opacity).clamp(0.0, 1.0);
                    let fp = fg_slice.map_or([0.0; 4], |r| r[i]);
                    write_blended_pixel(&mut dst_chunks[i], rgb, eff_a, bg_slice[i], fp);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_sprite_horizontal_lerp(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    sprite: &SrgbSpriteSurface,
    orig_x: f32,
    iy: i32,
    opacity: f32,
    bounds: (u32, u32, u32, u32),
) {
    let (ox0, oy0, ox1, oy1) = bounds;
    let (bg_x, bg_y) = bg_origin;
    let sw = sprite.width as usize;
    let sh = sprite.height as usize;
    let bg_w = bg.width as usize;
    let dst_w = dst.width as usize;
    let neg_x = -orig_x;
    let neg_x_floor = neg_x.floor();
    #[allow(clippy::cast_possible_truncation)]
    let base_x = neg_x_floor as i32;
    let tx = neg_x - neg_x_floor;
    let wx0 = 1.0 - tx;
    let wx1 = tx;
    let span_len = (ox1 - ox0) as usize;
    let bx0 = (ox0 - bg_x) as usize;
    let vx0 = ox0 as usize;

    for vy in oy0..oy1 {
        let Ok(sy) = usize::try_from(i32::try_from(vy).unwrap_or(i32::MAX) - iy) else {
            continue;
        };
        if sy >= sh {
            continue;
        }
        let sp_row = &sprite.srgb[sy * sw..(sy + 1) * sw];
        let bg_row_idx = (vy - bg_y) as usize;
        let bg_slice = &bg.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len];
        let dst_chunks = &mut dst.pixels
            [(vy as usize) * dst_w * 4 + vx0 * 4..(vy as usize) * dst_w * 4 + (vx0 + span_len) * 4]
            .as_chunks_mut::<4>()
            .0;
        let fg_slice = fg
            .map(|f| &f.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len])
            .filter(|row| row.iter().any(|p| p[3] > 0.0));

        let x0_start = i32::try_from(ox0)
            .unwrap_or(i32::MAX)
            .saturating_add(base_x);
        let mut p0 = usize::try_from(x0_start)
            .ok()
            .filter(|&c| c < sw)
            .map_or([0.0; 4], |c| sp_row[c]);
        for i in 0..span_len {
            let x1 = x0_start.saturating_add(i32::try_from(i + 1).unwrap_or(i32::MAX));
            let p1 = usize::try_from(x1)
                .ok()
                .filter(|&c| c < sw)
                .map_or([0.0; 4], |c| sp_row[c]);
            if p0[3] > 0.0 || p1[3] > 0.0 {
                let (rgb, pa) = lerp_two_premul_srgb(p0, p1, wx0, wx1);
                if pa > 0.0 {
                    let eff_a = (pa * opacity).clamp(0.0, 1.0);
                    let fp = fg_slice.map_or([0.0; 4], |r| r[i]);
                    write_blended_pixel(&mut dst_chunks[i], rgb, eff_a, bg_slice[i], fp);
                }
            }
            p0 = p1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn composite_sprite_bilinear(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    sprite: &SrgbSpriteSurface,
    sprite_origin: (f32, f32),
    opacity: f32,
    bounds: (u32, u32, u32, u32),
) {
    let (ox0, oy0, ox1, oy1) = bounds;
    let (orig_x, orig_y) = sprite_origin;
    let (bg_x, bg_y) = bg_origin;
    let sw = sprite.width as usize;
    let sh = sprite.height as usize;
    let bg_w = bg.width as usize;
    let dst_w = dst.width as usize;

    let neg_x = -orig_x;
    let col_base_f = neg_x.floor();
    #[allow(clippy::cast_possible_truncation)]
    let base_x = col_base_f as i32;
    let tx = neg_x - col_base_f;
    let wx0 = 1.0 - tx;
    let wx1 = tx;

    let neg_y = -orig_y;
    let row_base_f = neg_y.floor();
    #[allow(clippy::cast_possible_truncation)]
    let base_y = row_base_f as i32;
    let ty = neg_y - row_base_f;
    let wy0 = 1.0 - ty;
    let wy1 = ty;

    let w00 = wx0 * wy0;
    let w10 = wx1 * wy0;
    let w01 = wx0 * wy1;
    let w11 = wx1 * wy1;
    let span_len = (ox1 - ox0) as usize;
    let bx0 = (ox0 - bg_x) as usize;
    let vx0 = ox0 as usize;

    for vy in oy0..oy1 {
        let y0 = i32::try_from(vy).unwrap_or(i32::MAX).saturating_add(base_y);
        let row0 = usize::try_from(y0)
            .ok()
            .filter(|&r| r < sh)
            .map(|r| &sprite.srgb[r * sw..(r + 1) * sw]);
        let row1 = usize::try_from(y0.saturating_add(1))
            .ok()
            .filter(|&r| r < sh)
            .map(|r| &sprite.srgb[r * sw..(r + 1) * sw]);
        if row0.is_none() && row1.is_none() {
            continue;
        }
        let bg_row_idx = (vy - bg_y) as usize;
        let bg_slice = &bg.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len];
        let dst_chunks = &mut dst.pixels
            [(vy as usize) * dst_w * 4 + vx0 * 4..(vy as usize) * dst_w * 4 + (vx0 + span_len) * 4]
            .as_chunks_mut::<4>()
            .0;
        let fg_slice = fg
            .map(|f| &f.srgb[bg_row_idx * bg_w + bx0..bg_row_idx * bg_w + bx0 + span_len])
            .filter(|row| row.iter().any(|p| p[3] > 0.0));

        let x0_start = i32::try_from(ox0)
            .unwrap_or(i32::MAX)
            .saturating_add(base_x);
        let s_init = usize::try_from(x0_start).ok().filter(|&c| c < sw);
        let mut p00 = row0.zip(s_init).map_or([0.0; 4], |(r, c)| r[c]);
        let mut p01 = row1.zip(s_init).map_or([0.0; 4], |(r, c)| r[c]);
        for i in 0..span_len {
            let x1 = x0_start.saturating_add(i32::try_from(i + 1).unwrap_or(i32::MAX));
            let s1 = usize::try_from(x1).ok().filter(|&c| c < sw);
            let p10 = row0.zip(s1).map_or([0.0; 4], |(r, c)| r[c]);
            let p11 = row1.zip(s1).map_or([0.0; 4], |(r, c)| r[c]);
            let a00 = p00[3] * w00;
            let a10 = p10[3] * w10;
            let a01 = p01[3] * w01;
            let a11 = p11[3] * w11;
            let pa = a00 + a10 + a01 + a11;
            if pa > 0.0 {
                let eff_a = (pa * opacity).clamp(0.0, 1.0);
                let inv_pa = 1.0 / pa;
                let rgb = [
                    (p00[0] * a00 + p10[0] * a10 + p01[0] * a01 + p11[0] * a11) * inv_pa,
                    (p00[1] * a00 + p10[1] * a10 + p01[1] * a01 + p11[1] * a11) * inv_pa,
                    (p00[2] * a00 + p10[2] * a10 + p01[2] * a01 + p11[2] * a11) * inv_pa,
                ];
                let fp = fg_slice.map_or([0.0; 4], |r| r[i]);
                write_blended_pixel(&mut dst_chunks[i], rgb, eff_a, bg_slice[i], fp);
            }
            p00 = p10;
            p01 = p11;
        }
    }
}

pub(super) fn restore_bg_and_fg_rect(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    dirty: (u32, u32, u32, u32),
    thresholds: &[f32; 255],
) {
    let (left, top, right, bottom) = dirty;
    let (bg_x, bg_y) = bg_origin;
    let dst_w = dst.width as usize;
    let bg_w = bg.width as usize;
    let copy_w = (right - left) as usize;
    let copy_bytes = copy_w * 4;
    let bg_x_off = (left - bg_x) as usize;
    let dst_x_off = (left as usize) * 4;
    for vy in top..bottom {
        let bg_row_idx = (vy - bg_y) as usize;
        let bg_off = (bg_row_idx * bg_w + bg_x_off) * 4;
        let dst_off = (vy as usize) * dst_w * 4 + dst_x_off;
        dst.pixels[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&bg.rgba[bg_off..bg_off + copy_bytes]);
        if let Some(fg_surf) = fg {
            let fg_slice =
                &fg_surf.srgb[bg_row_idx * bg_w + bg_x_off..bg_row_idx * bg_w + bg_x_off + copy_w];
            if !fg_slice.iter().any(|p| p[3] > 0.0) {
                continue;
            }
            let fg_rgba_slice = &fg_surf.rgba
                [(bg_row_idx * bg_w + bg_x_off) * 4..(bg_row_idx * bg_w + bg_x_off + copy_w) * 4];
            let bg_slice =
                &bg.srgb[bg_row_idx * bg_w + bg_x_off..bg_row_idx * bg_w + bg_x_off + copy_w];
            let dst_chunks = &mut dst.pixels[dst_off..dst_off + copy_bytes]
                .as_chunks_mut::<4>()
                .0;
            for (i, ((&fp, &bp), dst_px)) in fg_slice
                .iter()
                .zip(bg_slice)
                .zip(dst_chunks.iter_mut())
                .enumerate()
            {
                if fp[3] <= 0.0 {
                    continue;
                }
                if fp[3] >= 1.0 {
                    let fg_b = i * 4;
                    dst_px.copy_from_slice(&fg_rgba_slice[fg_b..fg_b + 4]);
                } else {
                    let out = blend_srgb_straight(fp[0], fp[1], fp[2], fp[3], bp);
                    *dst_px = quantize_srgb_exact(out, thresholds);
                }
            }
        }
    }
}

/// Restores `dirty = (x0, y0, x1, y1)` in `dst` from `bg` (and optional static
/// foreground overlay `fg`, both anchored at `bg_origin`) and composites
/// `sprite` at `sprite_origin` with `opacity` directly into `dst` in sRGB
/// space (`fg over (sprite over bg)`).
///
/// Exact integer device-pixel origins use 1:1 pixel lookups and exact sRGB
/// transfer quantization for bit-exact parity with full-scene rasterization;
/// axis-aligned fractional translations use 2-tap vertical or horizontal lerp;
/// general fractional offsets use premultiplied-sRGB 4-tap bilinear filtering.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`);
/// CSS Transforms 1 §5; CSS Color 4 §4.4.
#[allow(clippy::too_many_arguments)]
pub fn composite_srgb_sprite_over_bg(
    dst: &mut Image,
    bg: &SrgbSpriteSurface,
    fg: Option<&SrgbSpriteSurface>,
    bg_origin: (u32, u32),
    sprite: &SrgbSpriteSurface,
    sprite_origin: (f32, f32),
    opacity: f32,
    dirty: (u32, u32, u32, u32),
) {
    let (left, top, right, bottom) = dirty;
    let (bg_x, bg_y) = bg_origin;
    if right <= left
        || bottom <= top
        || left < bg_x
        || top < bg_y
        || right > bg_x.saturating_add(bg.width)
        || bottom > bg_y.saturating_add(bg.height)
        || right > dst.width
        || bottom > dst.height
    {
        return;
    }
    if let Some(fg_surf) = fg
        && (fg_surf.width != bg.width || fg_surf.height != bg.height)
    {
        return;
    }

    let thresholds = srgb_roundtrip_thresholds();
    restore_bg_and_fg_rect(dst, bg, fg, bg_origin, dirty, thresholds);

    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 || sprite.width == 0 || sprite.height == 0 {
        return;
    }

    let (orig_x, orig_y) = sprite_origin;
    #[allow(clippy::cast_precision_loss)]
    let end_x = orig_x + (sprite.width as f32);
    #[allow(clippy::cast_precision_loss)]
    let end_y = orig_y + (sprite.height as f32);

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ox0 = (orig_x.floor().max(0.0) as u32).max(left);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let oy0 = (orig_y.floor().max(0.0) as u32).max(top);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ox1 = (end_x.ceil().max(0.0) as u32).min(right);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let oy1 = (end_y.ceil().max(0.0) as u32).min(bottom);
    if ox1 <= ox0 || oy1 <= oy0 {
        return;
    }

    let exact_x = (orig_x - orig_x.round()).abs() <= 1e-4;
    let exact_y = (orig_y - orig_y.round()).abs() <= 1e-4;
    let bounds = (ox0, oy0, ox1, oy1);

    if exact_x && exact_y {
        #[allow(clippy::cast_possible_truncation)]
        let ix = orig_x.round() as i32;
        #[allow(clippy::cast_possible_truncation)]
        let iy = orig_y.round() as i32;
        composite_sprite_exact_int(
            dst,
            bg,
            fg,
            bg_origin,
            sprite,
            (ix, iy),
            opacity,
            bounds,
            thresholds,
        );
    } else if exact_x {
        #[allow(clippy::cast_possible_truncation)]
        let ix = orig_x.round() as i32;
        composite_sprite_vertical_lerp(dst, bg, fg, bg_origin, sprite, ix, orig_y, opacity, bounds);
    } else if exact_y {
        #[allow(clippy::cast_possible_truncation)]
        let iy = orig_y.round() as i32;
        composite_sprite_horizontal_lerp(
            dst, bg, fg, bg_origin, sprite, orig_x, iy, opacity, bounds,
        );
    } else {
        composite_sprite_bilinear(
            dst,
            bg,
            fg,
            bg_origin,
            sprite,
            sprite_origin,
            opacity,
            bounds,
        );
    }
}
/// Spec: CSS Backgrounds 3 §2.4. Keep the tile origin fixed when clipping.
/// Euclidean remainder also handles pixels to the left or above the origin.
fn image_sample(center: f32, origin: f32, span: f32, pixels: f32, repeat: bool) -> f32 {
    let offset = center - origin;
    let distance = if repeat {
        offset.rem_euclid(span)
    } else {
        offset
    };
    (distance / span * pixels).floor().clamp(0.0, pixels - 1.0)
}

#[allow(clippy::too_many_arguments)]
fn build_image_x_samples(
    x0: u32,
    x1: u32,
    fb_ox: u32,
    dest_x0: f32,
    dest_w: f32,
    src_w: f32,
    img_stride: usize,
    repeat: bool,
    clip: Option<Rect>,
) -> Vec<(usize, usize)> {
    let mut x_samples = Vec::with_capacity((x1 - x0) as usize);
    for x in x0..x1 {
        let center_x = exact_u32_to_f32(x) + 0.5;
        if clip.is_some_and(|c| center_x < c.x0 || center_x >= c.x1) {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let sx = image_sample(center_x, dest_x0, dest_w, src_w, repeat) as u32;
        let px_off = (sx as usize).saturating_mul(4);
        if px_off + 4 <= img_stride {
            x_samples.push(((x - fb_ox) as usize, px_off));
        }
    }
    x_samples
}

fn blend_image_row(
    src_row: &[u8],
    dst_row: &mut [PremulLinearColor],
    x_samples: &[(usize, usize)],
    opacity: f32,
    decode_lut: &[f32; 256],
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    let mut last_rgba: Option<[u8; 4]> = None;
    let mut last_premul = transparent();
    for &(lx, px_off) in x_samples {
        let pixel = [
            src_row[px_off],
            src_row[px_off + 1],
            src_row[px_off + 2],
            src_row[px_off + 3],
        ];
        if pixel[3] == 0 {
            continue;
        }
        let premul = if last_rgba == Some(pixel) {
            last_premul
        } else {
            let alpha = f32::from(pixel[3]) / 255.0 * opacity;
            if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
                return Err(RasterError::Validation(
                    "image pixel is not representable".into(),
                ));
            }
            let p = PremulLinearColor::from_straight(LinearColor {
                r: decode_lut[usize::from(pixel[0])],
                g: decode_lut[usize::from(pixel[1])],
                b: decode_lut[usize::from(pixel[2])],
                a: alpha,
            });
            last_rgba = Some(pixel);
            last_premul = p;
            p
        };
        let dst = &mut dst_row[lx];
        if dst.a <= 0.0 && premul.a < 1.0 {
            let src_a = premul.a.clamp(0.0, 1.0);
            *dst = PremulLinearColor {
                r: premul.r.clamp(0.0, src_a),
                g: premul.g.clamp(0.0, src_a),
                b: premul.b.clamp(0.0, src_a),
                a: src_a,
            };
        } else {
            *dst = blender.blend(premul, *dst);
        }
    }
    Ok(())
}

/// Blits an sRGB image over the destination rect with nearest-neighbour
/// sampling, premultiplied source-over compositing, and an effect opacity.
///
/// Spec: CSS Images 3 §5.3 (default object sizing maps the whole image onto
/// the destination); Compositing and Blending Level 1 §5.1 (`source-over`).
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_image(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    tile: Option<Rect>,
    image: &Image,
    opacity: f32,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    if opacity == 0.0 {
        return Ok(());
    }
    let mut bounds = rect;
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(());
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(());
    };
    let Some((x0, y0, x1, y1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return Ok(());
    };
    let repeat = tile.is_some();
    let clip = if repeat { Some(bounds) } else { clip };
    let destination = tile.unwrap_or(rect);
    let dest_w = destination.width();
    let dest_h = destination.height();
    if !dest_w.is_finite() || !dest_h.is_finite() || dest_w <= 0.0 || dest_h <= 0.0 {
        return Ok(());
    }
    let src_w = exact_u32_to_f32(image.width);
    let src_h = exact_u32_to_f32(image.height);
    let decode_lut = crate::color::srgb_decode_u8_lut();
    let img_stride = (image.width as usize).saturating_mul(4);
    let fb_w = framebuffer.width as usize;
    let x_samples = build_image_x_samples(
        x0,
        x1,
        framebuffer.ox,
        destination.x0,
        dest_w,
        src_w,
        img_stride,
        repeat,
        clip,
    );
    if x_samples.is_empty() {
        return Ok(());
    }
    for y in y0..y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let sy = image_sample(center_y, destination.y0, dest_h, src_h, repeat) as u32;
        let Some(src_row_start) = (sy as usize).checked_mul(img_stride) else {
            continue;
        };
        let Some(src_row) = image
            .pixels
            .get(src_row_start..src_row_start.saturating_add(img_stride))
        else {
            continue;
        };
        let dst_row_start = ((y - framebuffer.oy) as usize) * fb_w;
        let dst_row = &mut framebuffer.pixels[dst_row_start..dst_row_start + fb_w];
        blend_image_row(src_row, dst_row, &x_samples, opacity, decode_lut, blender)?;
    }
    Ok(())
}
