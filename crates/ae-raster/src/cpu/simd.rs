//! Safe runtime-dispatched lane-parallel pixel kernels (`#![forbid(unsafe_code)]`).
//!
//! Runtime CPU feature detection uses safe `std::arch::is_*_feature_detected!`
//! macros. Under Tier 0 `#![forbid(unsafe_code)]` (no `unsafe` `#[target_feature]`
//! thunks), LLVM autovectorizes the 4-wide `[f32; 4]` kernels using baseline
//! target SIMD (NEON on aarch64, SSE2 on x86-64, or wider when compiled with
//! `-C target-cpu`). Arithmetic stays strictly ordered IEEE-754 binary32 with
//! zero `mul_add`/FMA so results match across backends.

use std::sync::OnceLock;

use crate::color::{PremulLinearColor, SRGB_LUT_LEN, srgb_decode_with_lut, srgb_encode_with_lut};
use crate::path::FillRule;

/// Runtime-selected SIMD execution profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SimdBackend {
    /// Strict 1-lane scalar reference kernels.
    Scalar,
    /// 4-wide lane-explicit kernels for `ARMv8` NEON targets.
    Neon,
    /// 4-wide lane-explicit kernels for x86 SSE4.2 targets.
    Sse42,
    /// 4-wide lane-explicit kernels for x86 AVX2 targets.
    Avx2,
}

impl SimdBackend {
    /// Detects the best supported SIMD profile once per process.
    #[must_use]
    pub fn detect() -> Self {
        static DETECTED: OnceLock<SimdBackend> = OnceLock::new();
        *DETECTED.get_or_init(detect_uncached)
    }

    /// Stable lowercase identifier for benchmarks and receipts.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Neon => "neon",
            Self::Sse42 => "sse4.2",
            Self::Avx2 => "avx2",
        }
    }

    /// Returns whether lane-wide batching is enabled for this backend.
    #[inline]
    const fn uses_wide_lanes(self) -> bool {
        !matches!(self, Self::Scalar)
    }
}

fn detect_uncached() -> SimdBackend {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            return SimdBackend::Neon;
        }
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            return SimdBackend::Avx2;
        }
        if std::arch::is_x86_feature_detected!("sse4.2") {
            return SimdBackend::Sse42;
        }
    }
    SimdBackend::Scalar
}

#[inline]
fn color_bits(c: PremulLinearColor) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

/// Blends a uniform premultiplied linear source over a destination row in sRGB space.
///
/// Hoists the source sRGB conversion out of the loop, reuses exact results across
/// identical destination runs, and processes varying opaque runs 4 pixels wide
/// when `backend` uses wide lanes.
pub(super) fn blend_uniform_srgb_row(
    dst: &mut [PremulLinearColor],
    src: PremulLinearColor,
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
    backend: SimdBackend,
) {
    if src.a <= 0.0 || dst.is_empty() {
        return;
    }
    if src.a >= 1.0 {
        let fill = PremulLinearColor {
            r: src.r.clamp(0.0, 1.0),
            g: src.g.clamp(0.0, 1.0),
            b: src.b.clamp(0.0, 1.0),
            a: 1.0,
        };
        dst.fill(fill);
        return;
    }
    let src_a = src.a.clamp(0.0, 1.0);
    let inv_src_a = 1.0 / src_a;
    let sr = srgb_encode_with_lut(src.r * inv_src_a, enc_lut);
    let sg = srgb_encode_with_lut(src.g * inv_src_a, enc_lut);
    let sb = srgb_encode_with_lut(src.b * inv_src_a, enc_lut);
    let inv_sa = 1.0 - src_a;
    let src_over_empty = PremulLinearColor {
        r: src.r.clamp(0.0, src_a),
        g: src.g.clamp(0.0, src_a),
        b: src.b.clamp(0.0, src_a),
        a: src_a,
    };
    let srgb_src = [sr * src_a, sg * src_a, sb * src_a];
    let mut last_bits: Option<[u32; 4]> = None;
    let mut last_out = src_over_empty;
    let mut blend_cached = |px: PremulLinearColor| -> PremulLinearColor {
        let bits = color_bits(px);
        if last_bits != Some(bits) {
            last_out = blend_one_uniform(
                px,
                srgb_src,
                src_a,
                inv_sa,
                src_over_empty,
                enc_lut,
                dec_lut,
            );
            last_bits = Some(bits);
        }
        last_out
    };

    if backend.uses_wide_lanes() {
        let (chunks, rem) = dst.as_chunks_mut::<4>();
        for chunk in chunks {
            let b0 = color_bits(chunk[0]);
            if color_bits(chunk[1]) == b0
                && color_bits(chunk[2]) == b0
                && color_bits(chunk[3]) == b0
            {
                let out = blend_cached(chunk[0]);
                chunk.fill(out);
            } else if chunk[0].a >= 1.0
                && chunk[1].a >= 1.0
                && chunk[2].a >= 1.0
                && chunk[3].a >= 1.0
            {
                blend_4_opaque_uniform(chunk, srgb_src, inv_sa, enc_lut, dec_lut);
            } else {
                for px in chunk.iter_mut() {
                    *px = blend_cached(*px);
                }
            }
        }
        for px in rem {
            *px = blend_cached(*px);
        }
        return;
    }

    for px in dst {
        *px = blend_cached(*px);
    }
}

/// Blends a uniform source scaled by per-pixel coverage `cov` over `dst` in sRGB space.
pub(super) fn blend_uniform_srgb_cov_row(
    dst: &mut [PremulLinearColor],
    src: PremulLinearColor,
    cov: &[f32],
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
    backend: SimdBackend,
) {
    if src.a <= 0.0 || dst.is_empty() {
        return;
    }
    let src_a_base = src.a.clamp(0.0, 1.0);
    let inv_base_a = 1.0 / src_a_base;
    let sr = srgb_encode_with_lut(src.r * inv_base_a, enc_lut);
    let sg = srgb_encode_with_lut(src.g * inv_base_a, enc_lut);
    let sb = srgb_encode_with_lut(src.b * inv_base_a, enc_lut);
    let solid_fill = PremulLinearColor {
        r: src.r.clamp(0.0, 1.0),
        g: src.g.clamp(0.0, 1.0),
        b: src.b.clamp(0.0, 1.0),
        a: 1.0,
    };
    let srgb_base = [sr * src_a_base, sg * src_a_base, sb * src_a_base];
    let inv_base_alpha = 1.0 - src_a_base;
    let src_over_empty_full = PremulLinearColor {
        r: src.r.clamp(0.0, src_a_base),
        g: src.g.clamp(0.0, src_a_base),
        b: src.b.clamp(0.0, src_a_base),
        a: src_a_base,
    };

    if backend.uses_wide_lanes() {
        let (dst_chunks, dst_rem) = dst.as_chunks_mut::<4>();
        let (cov_chunks, cov_rem) = cov.as_chunks::<4>();
        for (dc, cc) in dst_chunks.iter_mut().zip(cov_chunks) {
            if cc[0] == 0.0 && cc[1] == 0.0 && cc[2] == 0.0 && cc[3] == 0.0 {
                continue;
            }
            if cc[0] >= 1.0 && cc[1] >= 1.0 && cc[2] >= 1.0 && cc[3] >= 1.0 {
                if src_a_base >= 1.0 {
                    dc.fill(solid_fill);
                } else if dc[0].a >= 1.0 && dc[1].a >= 1.0 && dc[2].a >= 1.0 && dc[3].a >= 1.0 {
                    blend_4_opaque_uniform(dc, srgb_base, inv_base_alpha, enc_lut, dec_lut);
                } else {
                    for px in dc.iter_mut() {
                        *px = blend_one_uniform(
                            *px,
                            srgb_base,
                            src_a_base,
                            inv_base_alpha,
                            src_over_empty_full,
                            enc_lut,
                            dec_lut,
                        );
                    }
                }
                continue;
            }
            for (px, &c) in dc.iter_mut().zip(cc) {
                if c > 0.0 {
                    *px = blend_one_cov(*px, src, sr, sg, sb, c, solid_fill, enc_lut, dec_lut);
                }
            }
        }
        for (px, &c) in dst_rem.iter_mut().zip(cov_rem) {
            if c > 0.0 {
                *px = blend_one_cov(*px, src, sr, sg, sb, c, solid_fill, enc_lut, dec_lut);
            }
        }
        return;
    }

    for (px, &c) in dst.iter_mut().zip(cov) {
        if c > 0.0 {
            *px = blend_one_cov(*px, src, sr, sg, sb, c, solid_fill, enc_lut, dec_lut);
        }
    }
}

/// Integrates row winding deltas and partial edge areas into pixel coverage `[0, 1]`.
pub(super) fn integrate_coverage_row(
    cover: &[f32],
    area: &[f32],
    out: &mut [f32],
    fill_rule: FillRule,
    backend: SimdBackend,
) {
    let mut winding = 0.0_f32;
    if backend.uses_wide_lanes() && matches!(fill_rule, FillRule::NonZero) {
        let len = out.len();
        let (o_chunks, o_rem) = out.as_chunks_mut::<4>();
        let (c_chunks, c_rem) = cover[..len].as_chunks::<4>();
        let (a_chunks, a_rem) = area[..len].as_chunks::<4>();
        for ((oc, cc), ac) in o_chunks.iter_mut().zip(c_chunks).zip(a_chunks) {
            let w0 = winding + cc[0];
            let w1 = w0 + cc[1];
            let w2 = w1 + cc[2];
            let w3 = w2 + cc[3];
            winding = w3;
            let raw = [w0 + ac[0], w1 + ac[1], w2 + ac[2], w3 + ac[3]];
            oc[0] = raw[0].abs().clamp(0.0, 1.0);
            oc[1] = raw[1].abs().clamp(0.0, 1.0);
            oc[2] = raw[2].abs().clamp(0.0, 1.0);
            oc[3] = raw[3].abs().clamp(0.0, 1.0);
        }
        for ((o, &c), &a) in o_rem.iter_mut().zip(c_rem).zip(a_rem) {
            winding += c;
            *o = (winding + a).abs().clamp(0.0, 1.0);
        }
        return;
    }

    for ((o, &c), &a) in out.iter_mut().zip(cover).zip(area) {
        winding += c;
        let raw = (winding + a).abs();
        *o = match fill_rule {
            FillRule::NonZero => raw.clamp(0.0, 1.0),
            FillRule::EvenOdd => {
                let m = raw.rem_euclid(2.0);
                if m > 1.0 { 2.0 - m } else { m }
            }
        };
    }
}

#[inline]
fn blend_4_opaque_uniform(
    dst: &mut [PremulLinearColor; 4],
    srgb_src: [f32; 3],
    inv_sa: f32,
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
) {
    let mut dr = [0.0_f32; 4];
    let mut dg = [0.0_f32; 4];
    let mut db = [0.0_f32; 4];
    for i in 0..4 {
        dr[i] = srgb_encode_with_lut(dst[i].r, enc_lut);
        dg[i] = srgb_encode_with_lut(dst[i].g, enc_lut);
        db[i] = srgb_encode_with_lut(dst[i].b, enc_lut);
    }
    let or = [
        srgb_src[0] + dr[0] * inv_sa,
        srgb_src[0] + dr[1] * inv_sa,
        srgb_src[0] + dr[2] * inv_sa,
        srgb_src[0] + dr[3] * inv_sa,
    ];
    let og = [
        srgb_src[1] + dg[0] * inv_sa,
        srgb_src[1] + dg[1] * inv_sa,
        srgb_src[1] + dg[2] * inv_sa,
        srgb_src[1] + dg[3] * inv_sa,
    ];
    let ob = [
        srgb_src[2] + db[0] * inv_sa,
        srgb_src[2] + db[1] * inv_sa,
        srgb_src[2] + db[2] * inv_sa,
        srgb_src[2] + db[3] * inv_sa,
    ];
    for i in 0..4 {
        dst[i] = PremulLinearColor {
            r: srgb_decode_with_lut(or[i], dec_lut),
            g: srgb_decode_with_lut(og[i], dec_lut),
            b: srgb_decode_with_lut(ob[i], dec_lut),
            a: 1.0,
        };
    }
}

#[inline]
fn blend_one_uniform(
    dst: PremulLinearColor,
    srgb_src: [f32; 3],
    src_a: f32,
    inv_sa: f32,
    src_over_empty: PremulLinearColor,
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
) -> PremulLinearColor {
    if dst.a <= 0.0 {
        return src_over_empty;
    }
    if dst.a >= 1.0 {
        let or = srgb_src[0] + srgb_encode_with_lut(dst.r, enc_lut) * inv_sa;
        let og = srgb_src[1] + srgb_encode_with_lut(dst.g, enc_lut) * inv_sa;
        let ob = srgb_src[2] + srgb_encode_with_lut(dst.b, enc_lut) * inv_sa;
        return PremulLinearColor {
            r: srgb_decode_with_lut(or, dec_lut),
            g: srgb_decode_with_lut(og, dec_lut),
            b: srgb_decode_with_lut(ob, dec_lut),
            a: 1.0,
        };
    }
    let dst_alpha = dst.a.clamp(0.0, 1.0);
    let inv_dst_alpha = 1.0 / dst_alpha;
    let dr = srgb_encode_with_lut(dst.r * inv_dst_alpha, enc_lut);
    let dg = srgb_encode_with_lut(dst.g * inv_dst_alpha, enc_lut);
    let db = srgb_encode_with_lut(dst.b * inv_dst_alpha, enc_lut);
    let dst_weight = dst_alpha * inv_sa;
    let out_a = src_a + dst_weight;
    if out_a <= 0.0 {
        return PremulLinearColor {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
    }
    let inv_out_a = 1.0 / out_a;
    let or = (srgb_src[0] + dr * dst_weight) * inv_out_a;
    let og = (srgb_src[1] + dg * dst_weight) * inv_out_a;
    let ob = (srgb_src[2] + db * dst_weight) * inv_out_a;
    PremulLinearColor {
        r: srgb_decode_with_lut(or, dec_lut) * out_a,
        g: srgb_decode_with_lut(og, dec_lut) * out_a,
        b: srgb_decode_with_lut(ob, dec_lut) * out_a,
        a: out_a,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn blend_one_cov(
    dst: PremulLinearColor,
    base: PremulLinearColor,
    sr: f32,
    sg: f32,
    sb: f32,
    cov: f32,
    solid_fill: PremulLinearColor,
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
) -> PremulLinearColor {
    let scaled_a = base.a * cov;
    if scaled_a <= 0.0 {
        return dst;
    }
    if scaled_a >= 1.0 {
        return solid_fill;
    }
    let src_a = scaled_a.clamp(0.0, 1.0);
    let inv_sa = 1.0 - src_a;
    let srgb_src = [sr * src_a, sg * src_a, sb * src_a];
    let src_over_empty = PremulLinearColor {
        r: (base.r * cov).clamp(0.0, src_a),
        g: (base.g * cov).clamp(0.0, src_a),
        b: (base.b * cov).clamp(0.0, src_a),
        a: src_a,
    };
    blend_one_uniform(
        dst,
        srgb_src,
        src_a,
        inv_sa,
        src_over_empty,
        enc_lut,
        dec_lut,
    )
}
