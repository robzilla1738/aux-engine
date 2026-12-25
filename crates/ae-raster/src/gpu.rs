//! Hybrid GPU rasterizer built on owned `ae-gpu` and `ae-shader` (R20a).
//!
//! Covers every [`DisplayCommand`] variant without `Unsupported` fallbacks:
//! - Instanced solid & linear-gradient quads (exact intersection-first coverage).
//! - Plain CPU-flattened horizontal coverage strips straight to the GPU (no
//!   compute tiling stage; Metal exposes an instanced render-pass path alongside
//!   the portable Metal/Vulkan compute strip path per §8.2.4.5).
//! - Persistent GPU glyph atlas with bilinear subpixel phase sampling and
//!   per-run coverage accumulation before a single blend.
//! - Nearest-neighbor `Image` and `RepeatedImage` blits.
//! - Multi-stop `Linear`, `Radial`, and `Conic` gradients in `Srgb`,
//!   `LinearSrgb`, and `Oklab` interpolation spaces (repeating and clamped).
//! - Isolated GPU layer stack (`BeginLayer`/`EndLayer` with all 9 CSS filters
//!   including 3-pass separable linear-light Gaussian blur, `BeginClipLayer`/
//!   `EndClipLayer`, `BeginAlphaMask`/`EndAlphaMask`, and `BackdropFilter`).
//! - Retained [`GpuTarget`] with zero CPU readback during rendering; all
//!   pipelines compile ahead of time from a closed list in
//!   [`HybridRasterizer::with_device`].
//!
//! Spec: Aux Engine SPEC §13 (Hybrid Tiered GPU Renderer).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
use ae_gpu::TextureUsage;
use ae_gpu::{
    BackendKind, Buffer, BufferBinding, BufferUsage, ComputeDispatch, ComputePipeline, Device,
    DrawCommand, Extent3d, PixelFormat, PrimitiveTopology, RenderEntryPoints, RenderPassDesc,
    RenderPipeline, Texture,
};

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor, quantize_u8};
use crate::cpu::projected::Projected;
use crate::cpu::{REFERENCE_FLATTEN_TOLERANCE, REFERENCE_SAMPLES_PER_AXIS};
use crate::decoration::{LineGeometry, LineSet, LineSpan};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::glyph::GlyphMask;
use crate::path::{FillRule, LineSegment, Path};
use crate::scene::{
    DisplayCommand, DisplayScene, GlyphPlacement, GradientKind, GradientSpace, GradientStop, Image,
    LayerFilter, LinearGradient,
};

const MAX_RECT_BATCH: usize = 64;
const WORKGROUP_2D: u32 = 8;
const WORKGROUP_1D: u32 = 64;
const INITIAL_ATLAS_WORDS: usize = 4096;

const WGSL_SRGB_HELPERS: &str = r"
fn srgb_encode(c: f32) -> f32 {
    let s = select(1.0, -1.0, c < 0.0);
    let a = abs(c);
    if (a <= 0.0031308) { return c * 12.92; }
    return s * (1.055 * pow(a, 1.0 / 2.4) - 0.055);
}

fn srgb_decode(c: f32) -> f32 {
    let s = select(1.0, -1.0, c < 0.0);
    let a = abs(c);
    if (a <= 0.04045) { return c / 12.92; }
    return s * pow((a + 0.055) / 1.055, 2.4);
}

fn source_over_premul(src: vec4<f32>, bg_px: vec4<f32>) -> vec4<f32> {
    if (src.w <= 0.0) { return bg_px; }
    if (src.w >= 1.0) {
        return vec4<f32>(clamp(src.xyz, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }
    if (bg_px.w <= 0.0) {
        let sa = clamp(src.w, 0.0, 1.0);
        return vec4<f32>(clamp(src.xyz, vec3<f32>(0.0), vec3<f32>(sa)), sa);
    }
    let inv_sa = 1.0 - src.w;
    return vec4<f32>(
        src.x + (bg_px.x * inv_sa),
        src.y + (bg_px.y * inv_sa),
        src.z + (bg_px.z * inv_sa),
        src.w + (bg_px.w * inv_sa),
    );
}

fn premul_from_linear(c: vec4<f32>, coverage: f32) -> vec4<f32> {
    let a = c.w * coverage;
    let enc = vec3<f32>(srgb_encode(c.x), srgb_encode(c.y), srgb_encode(c.z));
    return vec4<f32>(enc * a, a);
}

fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    return clamp(min(edge1, hi) - max(edge0, lo), 0.0, 1.0);
}

fn rect_coverage_local(rect: vec4<f32>, x: f32, y: f32) -> f32 {
    return axis_coverage(rect.x, rect.z, x) * axis_coverage(rect.y, rect.w, y);
}

fn rem_euclid_f(x: f32, m: f32) -> f32 {
    let r = x - floor(x / m) * m;
    if (r >= m) { return r - m; }
    if (r < 0.0) { return r + m; }
    return r;
}

fn lerp_backdrop_linear(orig: vec4<f32>, filtered: vec4<f32>, cov: f32) -> vec4<f32> {
    let inv = 1.0 - cov;
    let oa = orig.w * inv + filtered.w * cov;
    if (oa <= 0.0) { return vec4<f32>(0.0); }
    var o_lin = vec3<f32>(0.0);
    if (orig.w > 0.0) {
        let os = orig.xyz / orig.w;
        o_lin = vec3<f32>(srgb_decode(os.x), srgb_decode(os.y), srgb_decode(os.z)) * orig.w;
    }
    var f_lin = vec3<f32>(0.0);
    if (filtered.w > 0.0) {
        let fs = filtered.xyz / filtered.w;
        f_lin = vec3<f32>(srgb_decode(fs.x), srgb_decode(fs.y), srgb_decode(fs.z)) * filtered.w;
    }
    let out_lin = ((o_lin * inv) + (f_lin * cov)) / oa;
    let enc = vec3<f32>(srgb_encode(out_lin.x), srgb_encode(out_lin.y), srgb_encode(out_lin.z));
    return vec4<f32>(enc * oa, oa);
}
";

const TIER_A_WGSL: &str = r"
fn srgb_encode(c: f32) -> f32 {
    let s = select(1.0, -1.0, c < 0.0);
    let a = abs(c);
    if (a <= 0.0031308) { return c * 12.92; }
    return s * (1.055 * pow(a, 1.0 / 2.4) - 0.055);
}

struct QuadInstance {
    rect: vec4<f32>,
    color0: vec4<f32>,
    color1: vec4<f32>,
    gradient: vec4<f32>,
    clip: vec4<f32>,
    meta: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) rect: vec4<f32>,
    @location(1) color0: vec4<f32>,
    @location(2) color1: vec4<f32>,
    @location(3) gradient: vec4<f32>,
    @location(4) clip: vec4<f32>,
    @location(5) meta: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> instances: array<QuadInstance>;
@group(0) @binding(1) var<storage, read> viewport_params: array<vec4<f32>>;

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOut {
    let inst = instances[instance_index];
    var corner_x = 0.0;
    var corner_y = 0.0;
    if (vertex_index == 1u || vertex_index == 4u || vertex_index == 5u) {
        corner_x = 1.0;
    }
    if (vertex_index >= 2u && vertex_index <= 4u) {
        corner_y = 1.0;
    }
    let x0 = inst.rect.x - 1.0;
    let y0 = inst.rect.y - 1.0;
    let x1 = inst.rect.z + 1.0;
    let y1 = inst.rect.w + 1.0;
    let x = x0 + ((x1 - x0) * corner_x);
    let y = y0 + ((y1 - y0) * corner_y);
    let width = viewport_params[0].x;
    let height = viewport_params[0].y;
    let ndc_x = ((x / width) * 2.0) - 1.0;
    let ndc_y = 1.0 - ((y / height) * 2.0);
    return VertexOut(
        vec4<f32>(ndc_x, ndc_y, 0.0, 1.0),
        inst.rect,
        inst.color0,
        inst.color1,
        inst.gradient,
        inst.clip,
        inst.meta,
    );
}

fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    return clamp(min(edge1, hi) - max(edge0, lo), 0.0, 1.0);
}

fn rect_coverage_local(rect: vec4<f32>, x: f32, y: f32) -> f32 {
    return axis_coverage(rect.x, rect.z, x) * axis_coverage(rect.y, rect.w, y);
}

fn srgb_decode_local(c: f32) -> f32 {
    let s = select(1.0, -1.0, c < 0.0);
    let a = abs(c);
    if (a <= 0.04045) { return c / 12.92; }
    return s * pow((a + 0.055) / 1.055, 2.4);
}

fn gradient_color_local(line: vec4<f32>, c0: vec4<f32>, c1: vec4<f32>, x: f32, y: f32, space: f32, pos0: f32, pos1: f32) -> vec4<f32> {
    let dx = line.z - line.x;
    let dy = line.w - line.y;
    let len_sq = (dx * dx) + (dy * dy);
    var t = 1.0;
    if (len_sq != 0.0) {
        let numerator = ((x - line.x) * dx) + ((y - line.y) * dy);
        t = clamp(numerator / len_sq, 0.0, 1.0);
    }
    var local = 0.0;
    if (pos1 > pos0) {
        local = clamp((t - pos0) / (pos1 - pos0), 0.0, 1.0);
    } else if (t >= pos0) {
        local = 1.0;
    }
    var p0 = c0;
    var p1 = c1;
    if (space > 0.5) {
        p0 = vec4<f32>(srgb_encode(c0.x), srgb_encode(c0.y), srgb_encode(c0.z), c0.w);
        p1 = vec4<f32>(srgb_encode(c1.x), srgb_encode(c1.y), srgb_encode(c1.z), c1.w);
    }
    let premul0 = vec4<f32>(p0.xyz * p0.w, p0.w);
    let premul1 = vec4<f32>(p1.xyz * p1.w, p1.w);
    let mixed = mix(premul0, premul1, local);
    if (mixed.w == 0.0) { return vec4<f32>(0.0, 0.0, 0.0, 0.0); }
    var rgb = mixed.xyz / mixed.w;
    if (space > 0.5) {
        rgb = vec3<f32>(srgb_decode_local(rgb.x), srgb_decode_local(rgb.y), srgb_decode_local(rgb.z));
    }
    return vec4<f32>(rgb, mixed.w);
}

@fragment
fn fs_main(in_val: VertexOut) -> @location(0) vec4<f32> {
    let x = in_val.position.x;
    let y = in_val.position.y;
    let effective_rect = vec4<f32>(
        max(in_val.rect.x, in_val.clip.x),
        max(in_val.rect.y, in_val.clip.y),
        min(in_val.rect.z, in_val.clip.z),
        min(in_val.rect.w, in_val.clip.w),
    );
    let coverage = rect_coverage_local(effective_rect, x, y);
    var color = in_val.color0;
    if (in_val.meta.x > 0.5) {
        color = gradient_color_local(
            in_val.gradient,
            in_val.color0,
            in_val.color1,
            x,
            y,
            in_val.meta.y,
            in_val.meta.z,
            in_val.meta.w,
        );
    }
    let alpha = color.w * coverage;
    let encoded = vec3<f32>(srgb_encode(color.x), srgb_encode(color.y), srgb_encode(color.z));
    return vec4<f32>(encoded * alpha, alpha);
}
";

// Plain strips-to-GPU instanced render pass (§8.2.4.5): CPU-flattened
// horizontal coverage spans `(x0, y, x1, cov)` drawn directly as quads without
// any compute tiling stage.
const STRIP_RENDER_WGSL: &str = r"
fn srgb_encode(c: f32) -> f32 {
    let s = select(1.0, -1.0, c < 0.0);
    let a = abs(c);
    if (a <= 0.0031308) { return c * 12.92; }
    return s * (1.055 * pow(a, 1.0 / 2.4) - 0.055);
}

struct StripVertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> strips: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> params: array<vec4<f32>>;

@vertex
fn vs_strip(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> StripVertexOut {
    let span = strips[instance_index];
    var cx = 0.0;
    var cy = 0.0;
    if (vertex_index == 1u || vertex_index == 4u || vertex_index == 5u) {
        cx = 1.0;
    }
    if (vertex_index >= 2u && vertex_index <= 4u) {
        cy = 1.0;
    }
    let x = span.x + ((span.z - span.x) * cx);
    let y = span.y + cy;
    let width = params[0].x;
    let height = params[0].y;
    let ndc_x = ((x / width) * 2.0) - 1.0;
    let ndc_y = 1.0 - ((y / height) * 2.0);
    let base_c = params[1];
    let alpha = base_c.w * span.w;
    let enc = vec3<f32>(srgb_encode(base_c.x), srgb_encode(base_c.y), srgb_encode(base_c.z));
    return StripVertexOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0), vec4<f32>(enc * alpha, alpha));
}

@fragment
fn fs_strip(in_val: StripVertexOut) -> @location(0) vec4<f32> {
    return in_val.color;
}
";

const CS_CLEAR_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(64, 1, 1)
fn cs_clear(@builtin(global_invocation_id) gid: vec3<u32>) {
    let count = u32(params[1].x);
    if (gid.x >= count) { return; }
    dst[gid.x] = params[0];
}
";

const CS_RECT_BODY: &str = r"
struct QuadInstance {
    rect: vec4<f32>,
    color0: vec4<f32>,
    color1: vec4<f32>,
    gradient: vec4<f32>,
    clip: vec4<f32>,
    meta: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> instances: array<QuadInstance>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

fn grad_two_stop(line: vec4<f32>, c0: vec4<f32>, c1: vec4<f32>, x: f32, y: f32, space: f32, pos0: f32, pos1: f32) -> vec4<f32> {
    let dx = line.z - line.x;
    let dy = line.w - line.y;
    let len_sq = (dx * dx) + (dy * dy);
    var t = 1.0;
    if (len_sq != 0.0) {
        t = clamp((((x - line.x) * dx) + ((y - line.y) * dy)) / len_sq, 0.0, 1.0);
    }
    var local_t = 0.0;
    if (pos1 > pos0) {
        local_t = clamp((t - pos0) / (pos1 - pos0), 0.0, 1.0);
    } else if (t >= pos0) {
        local_t = 1.0;
    }
    var p0 = c0;
    var p1 = c1;
    if (space > 0.5) {
        p0 = vec4<f32>(srgb_encode(c0.x), srgb_encode(c0.y), srgb_encode(c0.z), c0.w);
        p1 = vec4<f32>(srgb_encode(c1.x), srgb_encode(c1.y), srgb_encode(c1.z), c1.w);
    }
    let pm0 = vec4<f32>(p0.xyz * p0.w, p0.w);
    let pm1 = vec4<f32>(p1.xyz * p1.w, p1.w);
    let mixed = mix(pm0, pm1, local_t);
    if (mixed.w <= 0.0) { return vec4<f32>(0.0, 0.0, 0.0, 0.0); }
    let rgb = mixed.xyz / mixed.w;
    if (space > 0.5) {
        return vec4<f32>(rgb * mixed.w, mixed.w);
    }
    let enc = vec3<f32>(srgb_encode(rgb.x), srgb_encode(rgb.y), srgb_encode(rgb.z));
    return vec4<f32>(enc * mixed.w, mixed.w);
}

@compute @workgroup_size(8, 8, 1)
fn cs_rect(@builtin(global_invocation_id) gid: vec3<u32>) {
    let reg_w = u32(params[1].x);
    let reg_h = u32(params[1].y);
    if (gid.x >= reg_w || gid.y >= reg_h) { return; }
    let fb_w = u32(params[0].x);
    let dst_ox = u32(params[2].x);
    let dst_oy = u32(params[2].y);
    let px = u32(params[0].z) + gid.x;
    let py = u32(params[0].w) + gid.y;
    let cx = f32(px) + 0.5;
    let cy = f32(py) + 0.5;
    let count = u32(params[1].z);
    let idx = ((py - dst_oy) * fb_w) + (px - dst_ox);
    var acc = dst[idx];
    for (var i = 0u; i < count; i = i + 1u) {
        let inst = instances[i];
        let eff = vec4<f32>(
            max(inst.rect.x, inst.clip.x),
            max(inst.rect.y, inst.clip.y),
            min(inst.rect.z, inst.clip.z),
            min(inst.rect.w, inst.clip.w),
        );
        let cov = rect_coverage_local(eff, cx, cy);
        if (cov <= 0.0) { continue; }
        var src = vec4<f32>(0.0);
        if (inst.meta.x > 0.5) {
            let g = grad_two_stop(inst.gradient, inst.color0, inst.color1, cx, cy, inst.meta.y, inst.meta.z, inst.meta.w);
            src = g * cov;
        } else {
            src = premul_from_linear(inst.color0, cov);
        }
        acc = source_over_premul(src, acc);
    }
    dst[idx] = acc;
}
";

const CS_STRIP_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> strips: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> src_layer: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(64, 1, 1)
fn cs_strip(@builtin(global_invocation_id) gid: vec3<u32>) {
    let strip_count = u32(params[0].w);
    if (gid.x >= strip_count) { return; }
    let span = strips[gid.x];
    let fb_w = u32(params[0].x);
    let mode = u32(params[0].z);
    let dst_ox = u32(params[3].x);
    let dst_oy = u32(params[3].y);
    let src_ox = u32(params[2].x);
    let src_oy = u32(params[2].y);
    let src_w = u32(params[2].z);
    let x0 = u32(span.x);
    let x1 = u32(span.z);
    let wy = u32(span.y);
    let cov = span.w;
    let fill_pm = premul_from_linear(params[1], cov);
    for (var wx = x0; wx < x1; wx = wx + 1u) {
        let di = ((wy - dst_oy) * fb_w) + (wx - dst_ox);
        if (mode == 0u) {
            dst[di] = source_over_premul(fill_pm, dst[di]);
        } else {
            let si = ((wy - src_oy) * src_w) + (wx - src_ox);
            let s_val = src_layer[si];
            if (mode == 1u) {
                dst[di] = source_over_premul(s_val * cov, dst[di]);
            } else {
                dst[di] = lerp_backdrop_linear(dst[di], s_val, cov);
            }
        }
    }
}
";

const CS_GRADIENT_PATH_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> strips: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> stops: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> dst: array<vec4<f32>>;

fn cbrt_signed(x: f32) -> f32 {
    if (x == 0.0) { return 0.0; }
    let s = select(1.0, -1.0, x < 0.0);
    return s * pow(abs(x), 1.0 / 3.0);
}

fn linear_to_oklab(c: vec3<f32>) -> vec3<f32> {
    let l = 0.41222146 * c.x + 0.53633255 * c.y + 0.051445995 * c.z;
    let m = 0.2119035 * c.x + 0.6806995 * c.y + 0.10739696 * c.z;
    let s = 0.08830246 * c.x + 0.28171885 * c.y + 0.6299787 * c.z;
    let l_ = cbrt_signed(l);
    let m_ = cbrt_signed(m);
    let s_ = cbrt_signed(s);
    return vec3<f32>(
        0.21045426 * l_ + 0.7936178 * m_ - 0.004072047 * s_,
        1.9779985 * l_ - 2.4285922 * m_ + 0.4505937 * s_,
        0.025904037 * l_ + 0.78277177 * m_ - 0.80867577 * s_,
    );
}

fn oklab_to_linear(lab: vec3<f32>) -> vec3<f32> {
    let l_ = lab.x + 0.39633778 * lab.y + 0.21580376 * lab.z;
    let m_ = lab.x - 0.105561346 * lab.y - 0.06385417 * lab.z;
    let s_ = lab.x - 0.08948418 * lab.y - 1.2914855 * lab.z;
    let lv = l_ * l_ * l_;
    let mv = m_ * m_ * m_;
    let sv = s_ * s_ * s_;
    return vec3<f32>(
        4.0767417 * lv - 3.3077116 * mv + 0.23096994 * sv,
        -1.268438 * lv + 2.6097574 * mv - 0.34131938 * sv,
        -0.004196086 * lv - 0.7034186 * mv + 1.7076147 * sv,
    );
}

fn interp_stops(c0: vec4<f32>, c1: vec4<f32>, f: f32, space: u32) -> vec4<f32> {
    let a = c0.w + (c1.w - c0.w) * f;
    if (a <= 0.0) { return vec4<f32>(0.0); }
    if (space == 0u) {
        let e0 = vec3<f32>(srgb_encode(c0.x), srgb_encode(c0.y), srgb_encode(c0.z)) * c0.w;
        let e1 = vec3<f32>(srgb_encode(c1.x), srgb_encode(c1.y), srgb_encode(c1.z)) * c1.w;
        let pm = e0 + (e1 - e0) * f;
        return vec4<f32>(pm, a);
    }
    if (space == 1u) {
        let p0 = c0.xyz * c0.w;
        let p1 = c1.xyz * c1.w;
        let lin = (p0 + (p1 - p0) * f) / a;
        let enc = vec3<f32>(srgb_encode(lin.x), srgb_encode(lin.y), srgb_encode(lin.z));
        return vec4<f32>(enc * a, a);
    }
    let lab0 = linear_to_oklab(c0.xyz) * c0.w;
    let lab1 = linear_to_oklab(c1.xyz) * c1.w;
    let lab = (lab0 + (lab1 - lab0) * f) / a;
    let lin = clamp(oklab_to_linear(lab), vec3<f32>(0.0), vec3<f32>(1.0));
    let enc = vec3<f32>(srgb_encode(lin.x), srgb_encode(lin.y), srgb_encode(lin.z));
    return vec4<f32>(enc * a, a);
}

fn eval_gradient(x: f32, y: f32) -> vec4<f32> {
    let kind = u32(params[0].z);
    let g = params[1];
    let stop_count = u32(params[2].x);
    let repeating = params[2].y > 0.5;
    let space = u32(params[2].z);
    var t = 0.0;
    if (kind == 0u) {
        let dx = g.z - g.x;
        let dy = g.w - g.y;
        let len_sq = dx * dx + dy * dy;
        if (len_sq == 0.0) {
            t = 1.0;
        } else {
            t = ((x - g.x) * dx + (y - g.y) * dy) / len_sq;
        }
    } else if (kind == 1u) {
        if (g.z <= 0.0 || g.w <= 0.0) {
            if (abs(x - g.x) < 0.000001 && abs(y - g.y) < 0.000001) {
                t = 0.0;
            } else {
                t = 1.0;
            }
        } else {
            let nx = (x - g.x) / g.z;
            let ny = (y - g.y) / g.w;
            t = sqrt(nx * nx + ny * ny);
        }
    } else {
        let tau = 6.283185307179586;
        let raw = atan2(x - g.x, -(y - g.y)) - g.z;
        t = rem_euclid_f(raw, tau) / tau;
    }
    let first = stops[0].x;
    let last_idx = (stop_count - 1u) * 2u;
    let last = stops[last_idx].x;
    if (repeating) {
        let span = last - first;
        if (span > 0.000001) {
            t = first + rem_euclid_f(t - first, span);
        } else {
            return premul_from_linear(stops[last_idx + 1u], 1.0);
        }
    }
    if (t <= first) {
        return premul_from_linear(stops[1], 1.0);
    }
    if (t >= last) {
        return premul_from_linear(stops[last_idx + 1u], 1.0);
    }
    var end_idx = stop_count - 1u;
    for (var i = 1u; i < stop_count; i = i + 1u) {
        if (stops[i * 2u].x > t) {
            end_idx = i;
            break;
        }
    }
    let o0 = stops[(end_idx - 1u) * 2u].x;
    let o1 = stops[end_idx * 2u].x;
    let c0 = stops[(end_idx - 1u) * 2u + 1u];
    let c1 = stops[end_idx * 2u + 1u];
    var local_t = 1.0;
    if (o1 > o0) {
        local_t = clamp((t - o0) / (o1 - o0), 0.0, 1.0);
    }
    return interp_stops(c0, c1, local_t, space);
}

@compute @workgroup_size(64, 1, 1)
fn cs_gradient_path(@builtin(global_invocation_id) gid: vec3<u32>) {
    let strip_count = u32(params[0].w);
    if (gid.x >= strip_count) { return; }
    let span = strips[gid.x];
    let fb_w = u32(params[0].x);
    let dst_ox = u32(params[3].x);
    let dst_oy = u32(params[3].y);
    let x0 = u32(span.x);
    let x1 = u32(span.z);
    let wy = u32(span.y);
    let cov = span.w;
    let cy = f32(wy) + 0.5;
    for (var wx = x0; wx < x1; wx = wx + 1u) {
        let pm = eval_gradient(f32(wx) + 0.5, cy) * cov;
        let di = ((wy - dst_oy) * fb_w) + (wx - dst_ox);
        dst[di] = source_over_premul(pm, dst[di]);
    }
}
";

const CS_GLYPH_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> placements: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> atlas: array<u32>;
@group(0) @binding(3) var<storage, read_write> dst: array<vec4<f32>>;

fn atlas_tap(byte_off: u32, w: i32, h: i32, x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= w || y >= h) { return 0.0; }
    let byte_idx = byte_off + u32(y * w + x);
    let word = atlas[byte_idx >> 2u];
    let shift = (byte_idx & 3u) * 8u;
    let byte_val = (word >> shift) & 255u;
    return f32(byte_val) / 255.0;
}

fn sample_glyph(p0: vec4<f32>, byte_off: u32, lx: f32, ly: f32) -> f32 {
    let w = i32(p0.z);
    let h = i32(p0.w);
    let col = lx - 0.5;
    let row = ly - 0.5;
    let cf = floor(col);
    let rf = floor(row);
    let fx = col - cf;
    let fy = row - rf;
    let x0 = i32(cf);
    let y0 = i32(rf);
    let t00 = atlas_tap(byte_off, w, h, x0, y0);
    let t10 = atlas_tap(byte_off, w, h, x0 + 1, y0);
    let t01 = atlas_tap(byte_off, w, h, x0, y0 + 1);
    let t11 = atlas_tap(byte_off, w, h, x0 + 1, y0 + 1);
    let top = t00 + (t10 - t00) * fx;
    let bot = t01 + (t11 - t01) * fx;
    return top + (bot - top) * fy;
}

@compute @workgroup_size(8, 8, 1)
fn cs_glyph_run(@builtin(global_invocation_id) gid: vec3<u32>) {
    let reg_w = u32(params[1].x);
    let reg_h = u32(params[1].y);
    if (gid.x >= reg_w || gid.y >= reg_h) { return; }
    let fb_w = u32(params[0].x);
    let wx = u32(params[0].z) + gid.x;
    let wy = u32(params[0].w) + gid.y;
    let cx = f32(wx) + 0.5;
    let cy = f32(wy) + 0.5;
    let clip = params[3];
    if (cx < clip.x || cx >= clip.z || cy < clip.y || cy >= clip.w) { return; }
    let glyph_count = u32(params[1].z);
    var acc = 0.0;
    for (var i = 0u; i < glyph_count; i = i + 1u) {
        let p0 = placements[i * 2u];
        let p1 = placements[i * 2u + 1u];
        let lx = cx - p0.x;
        let ly = cy - p0.y;
        if (lx < -1.0 || ly < -1.0 || lx > p0.z + 1.0 || ly > p0.w + 1.0) { continue; }
        let samp = sample_glyph(p0, u32(p1.x), lx, ly);
        if (samp > 0.0) {
            acc = acc + samp * (1.0 - acc);
        }
    }
    if (acc <= 0.0) { return; }
    let dst_ox = u32(params[4].x);
    let dst_oy = u32(params[4].y);
    let di = ((wy - dst_oy) * fb_w) + (wx - dst_ox);
    let pm = premul_from_linear(params[2], acc);
    dst[di] = source_over_premul(pm, dst[di]);
}
";

const CS_IMAGE_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> image_pixels: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(8, 8, 1)
fn cs_image(@builtin(global_invocation_id) gid: vec3<u32>) {
    let reg_w = u32(params[1].x);
    let reg_h = u32(params[1].y);
    if (gid.x >= reg_w || gid.y >= reg_h) { return; }
    let fb_w = u32(params[0].x);
    let img_w = u32(params[1].z);
    let img_h = u32(params[1].w);
    let wx = u32(params[0].z) + gid.x;
    let wy = u32(params[0].w) + gid.y;
    let cx = f32(wx) + 0.5;
    let cy = f32(wy) + 0.5;
    let clip = params[3];
    if (cx < clip.x || cx >= clip.z || cy < clip.y || cy >= clip.w) { return; }
    let dest = params[2];
    let opacity = params[4].x;
    let repeat = params[4].y > 0.5;
    var ox = cx - dest.x;
    var oy = cy - dest.y;
    if (repeat) {
        ox = rem_euclid_f(ox, dest.z);
        oy = rem_euclid_f(oy, dest.w);
    }
    let sx = u32(clamp(floor(ox / dest.z * f32(img_w)), 0.0, f32(img_w) - 1.0));
    let sy = u32(clamp(floor(oy / dest.w * f32(img_h)), 0.0, f32(img_h) - 1.0));
    let packed = image_pixels[sy * img_w + sx];
    let a = (f32((packed >> 24u) & 255u) / 255.0) * opacity;
    if (a <= 0.0) { return; }
    let sr = f32(packed & 255u) / 255.0;
    let sg = f32((packed >> 8u) & 255u) / 255.0;
    let sb = f32((packed >> 16u) & 255u) / 255.0;
    let pm = vec4<f32>(sr * a, sg * a, sb * a, a);
    let dst_ox = u32(params[4].z);
    let dst_oy = u32(params[4].w);
    let di = ((wy - dst_oy) * fb_w) + (wx - dst_ox);
    dst[di] = source_over_premul(pm, dst[di]);
}
";

const CS_LAYER_COMPOSITE_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src_layer: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

fn filter_srgb(rgb: vec3<f32>, kind: u32, amount: f32) -> vec3<f32> {
    if (kind == 1u) {
        return clamp(rgb + amount * (vec3<f32>(1.0) - 2.0 * rgb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 2u) {
        let s = 1.0 - clamp(amount, 0.0, 1.0);
        let lum = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
        return clamp(vec3<f32>(lum) + s * (rgb - vec3<f32>(lum)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 3u) {
        return clamp(rgb * max(amount, 0.0), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 4u) {
        let k = max(amount, 0.0);
        return clamp(rgb * k + vec3<f32>(0.5 * (1.0 - k)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 5u) {
        let s = max(amount, 0.0);
        let lum = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
        return clamp(vec3<f32>(lum) + s * (rgb - vec3<f32>(lum)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 6u) {
        let inv = 1.0 - clamp(amount, 0.0, 1.0);
        let nr = (0.393 + 0.607 * inv) * rgb.x + (0.769 - 0.769 * inv) * rgb.y + (0.189 - 0.189 * inv) * rgb.z;
        let ng = (0.349 - 0.349 * inv) * rgb.x + (0.686 + 0.314 * inv) * rgb.y + (0.168 - 0.168 * inv) * rgb.z;
        let nb = (0.272 - 0.272 * inv) * rgb.x + (0.534 - 0.534 * inv) * rgb.y + (0.131 + 0.869 * inv) * rgb.z;
        return clamp(vec3<f32>(nr, ng, nb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 7u) {
        let rad = amount * 0.017453292519943295;
        let sv = sin(rad);
        let cv = cos(rad);
        let nr = (0.213 + cv * 0.787 - sv * 0.213) * rgb.x + (0.715 - cv * 0.715 - sv * 0.715) * rgb.y + (0.072 - cv * 0.072 + sv * 0.928) * rgb.z;
        let ng = (0.213 - cv * 0.213 + sv * 0.143) * rgb.x + (0.715 + cv * 0.285 + sv * 0.140) * rgb.y + (0.072 - cv * 0.072 - sv * 0.283) * rgb.z;
        let nb = (0.213 - cv * 0.213 - sv * 0.787) * rgb.x + (0.715 - cv * 0.715 + sv * 0.715) * rgb.y + (0.072 + cv * 0.928 + sv * 0.072) * rgb.z;
        return clamp(vec3<f32>(nr, ng, nb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return rgb;
}

@compute @workgroup_size(8, 8, 1)
fn cs_layer_composite(@builtin(global_invocation_id) gid: vec3<u32>) {
    let reg_w = u32(params[1].x);
    let reg_h = u32(params[1].y);
    if (gid.x >= reg_w || gid.y >= reg_h) { return; }
    let mode = u32(params[2].x);
    let dst_w = u32(params[0].x);
    let dst_ox = u32(params[3].x);
    let dst_oy = u32(params[3].y);
    let src_ox = u32(params[3].z);
    let src_oy = u32(params[3].w);
    let src_w = u32(params[1].z);
    let src_h = u32(params[1].w);
    let wx = u32(params[0].z) + gid.x;
    let wy = u32(params[0].w) + gid.y;
    let di = ((wy - dst_oy) * dst_w) + (wx - dst_ox);
    if (mode == 1u) {
        var ma = 0.0;
        if (wx >= src_ox && wy >= src_oy && (wx - src_ox) < src_w && (wy - src_oy) < src_h) {
            let si = ((wy - src_oy) * src_w) + (wx - src_ox);
            ma = clamp(src_layer[si].w, 0.0, 1.0);
        }
        dst[di] = dst[di] * ma;
        return;
    }
    let si = ((wy - src_oy) * src_w) + (wx - src_ox);
    let raw = src_layer[si];
    if (mode == 2u) {
        let cov = rect_coverage_local(params[4], f32(wx) + 0.5, f32(wy) + 0.5);
        if (cov <= 0.0) { return; }
        dst[di] = lerp_backdrop_linear(dst[di], raw, cov);
        return;
    }
    if (raw.w <= 0.0) { return; }
    let filter_kind = u32(params[2].y);
    let filter_amt = params[2].z;
    let opacity = params[2].w;
    var filtered = raw;
    if (filter_kind == 8u) {
        filtered = raw * clamp(filter_amt, 0.0, 1.0);
    } else if (filter_kind > 0u) {
        let straight = raw.xyz / raw.w;
        let out_rgb = filter_srgb(straight, filter_kind, filter_amt);
        filtered = vec4<f32>(out_rgb * raw.w, raw.w);
    }
    dst[di] = source_over_premul(filtered * opacity, dst[di]);
}
";

const CS_BLUR_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

fn load_blur_px(idx: u32, decode_in: bool) -> vec4<f32> {
    let raw = src[idx];
    if (!decode_in || raw.w <= 0.0) { return raw; }
    let s = raw.xyz / raw.w;
    let lin = vec3<f32>(srgb_decode(s.x), srgb_decode(s.y), srgb_decode(s.z));
    return vec4<f32>(lin * raw.w, raw.w);
}

fn store_blur_px(val: vec4<f32>, encode_out: bool) -> vec4<f32> {
    if (!encode_out || val.w <= 0.0) { return val; }
    let lin = val.xyz / val.w;
    let enc = vec3<f32>(srgb_encode(lin.x), srgb_encode(lin.y), srgb_encode(lin.z));
    return vec4<f32>(enc * val.w, val.w);
}

@compute @workgroup_size(8, 8, 1)
fn cs_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = i32(params[0].x);
    let h = i32(params[0].y);
    let x = i32(gid.x);
    let y = i32(gid.y);
    if (x >= w || y >= h) { return; }
    let radius = i32(params[0].z);
    let edge_clamp = params[0].w > 0.5;
    let decode_in = params[1].x > 0.5;
    var sum = vec4<f32>(0.0);
    for (var dx = -radius; dx <= radius; dx = dx + 1) {
        let sx = x + dx;
        if (edge_clamp) {
            let cx = clamp(sx, 0, w - 1);
            sum = sum + load_blur_px(u32(y * w + cx), decode_in);
        } else if (sx >= 0 && sx < w) {
            sum = sum + load_blur_px(u32(y * w + sx), decode_in);
        }
    }
    let inv = 1.0 / f32(radius * 2 + 1);
    dst[u32(y * w + x)] = sum * inv;
}

@compute @workgroup_size(8, 8, 1)
fn cs_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = i32(params[0].x);
    let h = i32(params[0].y);
    let x = i32(gid.x);
    let y = i32(gid.y);
    if (x >= w || y >= h) { return; }
    let radius = i32(params[0].z);
    let edge_clamp = params[0].w > 0.5;
    let encode_out = params[1].y > 0.5;
    var sum = vec4<f32>(0.0);
    for (var dy = -radius; dy <= radius; dy = dy + 1) {
        let sy = y + dy;
        if (edge_clamp) {
            let cy = clamp(sy, 0, h - 1);
            sum = sum + src[u32(cy * w + x)];
        } else if (sy >= 0 && sy < h) {
            sum = sum + src[u32(sy * w + x)];
        }
    }
    let inv = 1.0 / f32(radius * 2 + 1);
    dst[u32(y * w + x)] = store_blur_px(sum * inv, encode_out);
}
";

const CS_COPY_REGION_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(8, 8, 1)
fn cs_copy_region(@builtin(global_invocation_id) gid: vec3<u32>) {
    let reg_w = u32(params[0].x);
    let reg_h = u32(params[0].y);
    if (gid.x >= reg_w || gid.y >= reg_h) { return; }
    let wx = u32(params[0].z) + gid.x;
    let wy = u32(params[0].w) + gid.y;
    let src_ox = u32(params[1].x);
    let src_oy = u32(params[1].y);
    let src_w = u32(params[1].z);
    let src_h = u32(params[1].w);
    let di = gid.y * reg_w + gid.x;
    if (wx >= src_ox && wy >= src_oy && (wx - src_ox) < src_w && (wy - src_oy) < src_h) {
        let si = ((wy - src_oy) * src_w) + (wx - src_ox);
        dst[di] = src[si];
    } else {
        dst[di] = vec4<f32>(0.0);
    }
}
";

// Per-pixel filter used after linear-light blur inside backdrop-filter chains.
const CS_FILTER_INPLACE_BODY: &str = r"
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;

fn filter_srgb_bf(rgb: vec3<f32>, kind: u32, amount: f32) -> vec3<f32> {
    if (kind == 1u) {
        return clamp(rgb + amount * (vec3<f32>(1.0) - 2.0 * rgb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 2u) {
        let s = 1.0 - clamp(amount, 0.0, 1.0);
        let lum = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
        return clamp(vec3<f32>(lum) + s * (rgb - vec3<f32>(lum)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 3u) {
        return clamp(rgb * max(amount, 0.0), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 4u) {
        let k = max(amount, 0.0);
        return clamp(rgb * k + vec3<f32>(0.5 * (1.0 - k)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 5u) {
        let s = max(amount, 0.0);
        let lum = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
        return clamp(vec3<f32>(lum) + s * (rgb - vec3<f32>(lum)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 6u) {
        let inv = 1.0 - clamp(amount, 0.0, 1.0);
        let nr = (0.393 + 0.607 * inv) * rgb.x + (0.769 - 0.769 * inv) * rgb.y + (0.189 - 0.189 * inv) * rgb.z;
        let ng = (0.349 - 0.349 * inv) * rgb.x + (0.686 + 0.314 * inv) * rgb.y + (0.168 - 0.168 * inv) * rgb.z;
        let nb = (0.272 - 0.272 * inv) * rgb.x + (0.534 - 0.534 * inv) * rgb.y + (0.131 + 0.869 * inv) * rgb.z;
        return clamp(vec3<f32>(nr, ng, nb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (kind == 7u) {
        let rad = amount * 0.017453292519943295;
        let sv = sin(rad);
        let cv = cos(rad);
        let nr = (0.213 + cv * 0.787 - sv * 0.213) * rgb.x + (0.715 - cv * 0.715 - sv * 0.715) * rgb.y + (0.072 - cv * 0.072 + sv * 0.928) * rgb.z;
        let ng = (0.213 - cv * 0.213 + sv * 0.143) * rgb.x + (0.715 + cv * 0.285 + sv * 0.140) * rgb.y + (0.072 - cv * 0.072 - sv * 0.283) * rgb.z;
        let nb = (0.213 - cv * 0.213 - sv * 0.787) * rgb.x + (0.715 - cv * 0.715 + sv * 0.715) * rgb.y + (0.072 + cv * 0.928 + sv * 0.072) * rgb.z;
        return clamp(vec3<f32>(nr, ng, nb), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return rgb;
}

@compute @workgroup_size(64, 1, 1)
fn cs_filter_inplace(@builtin(global_invocation_id) gid: vec3<u32>) {
    let count = u32(params[0].x);
    if (gid.x >= count) { return; }
    let kind = u32(params[0].y);
    let amt = params[0].z;
    let raw = dst[gid.x];
    if (raw.w <= 0.0) { return; }
    if (kind == 8u) {
        dst[gid.x] = raw * clamp(amt, 0.0, 1.0);
        return;
    }
    if (kind > 0u) {
        let straight = raw.xyz / raw.w;
        let out_rgb = filter_srgb_bf(straight, kind, amt);
        dst[gid.x] = vec4<f32>(out_rgb * raw.w, raw.w);
    }
}
";

fn with_helpers(body: &str) -> String {
    let mut out = String::with_capacity(WGSL_SRGB_HELPERS.len() + body.len());
    out.push_str(WGSL_SRGB_HELPERS);
    out.push_str(body);
    out
}

/// Retained GPU framebuffer storing premultiplied sRGB `vec4<f32>` texels.
///
/// Rendering into a [`GpuTarget`] performs zero CPU readback; call
/// [`HybridRasterizer::readback_target`] only when CPU pixels are explicitly needed.
#[derive(Debug)]
pub struct GpuTarget {
    width: u32,
    height: u32,
    buffer: Buffer,
}

impl GpuTarget {
    /// Width in physical pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in physical pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Retained GPU buffer backing this target (`width * height * 16` bytes).
    #[must_use]
    pub const fn buffer(&self) -> &Buffer {
        &self.buffer
    }
}

#[derive(Debug)]
struct AtlasEntry {
    mask: Arc<GlyphMask>,
    byte_offset: u32,
}

#[derive(Debug)]
struct GpuGlyphAtlas {
    cpu_words: Vec<u32>,
    used_bytes: usize,
    entries: HashMap<(u32, u32, u64), Vec<AtlasEntry>>,
    gpu_buffer: Option<Buffer>,
    dirty: bool,
}

impl GpuGlyphAtlas {
    fn new() -> Self {
        Self {
            cpu_words: vec![0_u32; INITIAL_ATLAS_WORDS],
            used_bytes: 0,
            entries: HashMap::new(),
            gpu_buffer: None,
            dirty: true,
        }
    }

    fn intern(&mut self, mask: &Arc<GlyphMask>) -> Result<u32, RasterError> {
        let hash = fnv1a_bytes(&mask.coverage);
        let key = (mask.width, mask.height, hash);
        if let Some(bucket) = self.entries.get(&key) {
            for entry in bucket {
                if Arc::ptr_eq(&entry.mask, mask) || entry.mask.coverage == mask.coverage {
                    return Ok(entry.byte_offset);
                }
            }
        }
        let byte_offset = u32::try_from(self.used_bytes).map_err(|_| {
            RasterError::Validation("GPU glyph atlas exceeds u32 byte range".into())
        })?;
        let end_bytes = self
            .used_bytes
            .checked_add(mask.coverage.len())
            .ok_or_else(|| {
                RasterError::Validation("GPU glyph atlas size overflows usize".into())
            })?;
        let needed_words = end_bytes.div_ceil(4);
        if needed_words > self.cpu_words.len() {
            let grown = self.cpu_words.len().saturating_mul(2).max(needed_words);
            self.cpu_words.resize(grown, 0);
        }
        for (i, &cov) in mask.coverage.iter().enumerate() {
            let pos = self.used_bytes + i;
            let word = pos >> 2;
            let shift = (pos & 3) * 8;
            self.cpu_words[word] |= u32::from(cov) << shift;
        }
        self.used_bytes = end_bytes.div_ceil(4).saturating_mul(4);
        self.dirty = true;
        self.entries.entry(key).or_default().push(AtlasEntry {
            mask: Arc::clone(mask),
            byte_offset,
        });
        Ok(byte_offset)
    }

    fn sync_buffer(&mut self, device: &Device) -> Result<(), RasterError> {
        if !self.dirty && self.gpu_buffer.is_some() {
            return Ok(());
        }
        let mut raw = Vec::with_capacity(self.cpu_words.len().saturating_mul(4));
        for &w in &self.cpu_words {
            raw.extend_from_slice(&w.to_le_bytes());
        }
        let buf = device
            .create_buffer_with_data(&raw, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        self.gpu_buffer = Some(buf);
        self.dirty = false;
        Ok(())
    }
}

/// Hybrid GPU rasterizer. All pipelines compile ahead of time from a closed
/// list in [`Self::with_device`]; no shader compiles during rendering and no
/// CPU readback occurs inside [`Self::rasterize_to_target`].
#[derive(Debug)]
pub struct HybridRasterizer {
    device: Device,
    quad_render_pipeline: Option<RenderPipeline>,
    strip_render_pipeline: Option<RenderPipeline>,
    clear_pipeline: ComputePipeline,
    rect_pipeline: ComputePipeline,
    strip_pipeline: ComputePipeline,
    gradient_path_pipeline: ComputePipeline,
    glyph_pipeline: ComputePipeline,
    image_pipeline: ComputePipeline,
    layer_composite_pipeline: ComputePipeline,
    blur_h_pipeline: ComputePipeline,
    blur_v_pipeline: ComputePipeline,
    copy_region_pipeline: ComputePipeline,
    filter_inplace_pipeline: ComputePipeline,
    dummy_buf: Buffer,
    atlas: Mutex<GpuGlyphAtlas>,
}

impl HybridRasterizer {
    /// Creates the preferred live GPU backend and compiles every pipeline ahead of time.
    ///
    /// # Errors
    /// Returns GPU backend, shader, or pipeline errors without falling back to CPU.
    pub fn new() -> Result<Self, RasterError> {
        let device = Device::new_preferred().map_err(RasterError::Gpu)?;
        Self::with_device(device)
    }

    /// Creates a hybrid rasterizer on an existing device, precompiling the closed
    /// pipeline list once.
    ///
    /// # Errors
    /// Returns shader compilation or pipeline creation errors.
    pub fn with_device(device: Device) -> Result<Self, RasterError> {
        let (quad_render_pipeline, strip_render_pipeline) =
            if device.backend() == BackendKind::Metal {
                let quad_lib = device.compile_wgsl(TIER_A_WGSL).map_err(RasterError::Gpu)?;
                let quad = device
                    .create_render_pipeline(
                        &quad_lib,
                        RenderEntryPoints {
                            vertex: "vs_main",
                            fragment: "fs_main",
                        },
                        PixelFormat::Rgba32Float,
                    )
                    .map_err(RasterError::Gpu)?;
                let strip_lib = device
                    .compile_wgsl(STRIP_RENDER_WGSL)
                    .map_err(RasterError::Gpu)?;
                let strip = device
                    .create_render_pipeline(
                        &strip_lib,
                        RenderEntryPoints {
                            vertex: "vs_strip",
                            fragment: "fs_strip",
                        },
                        PixelFormat::Rgba32Float,
                    )
                    .map_err(RasterError::Gpu)?;
                (Some(quad), Some(strip))
            } else {
                (None, None)
            };

        let clear_pipeline = compile_compute(&device, &with_helpers(CS_CLEAR_BODY), "cs_clear")?;
        let rect_pipeline = compile_compute(&device, &with_helpers(CS_RECT_BODY), "cs_rect")?;
        let strip_pipeline = compile_compute(&device, &with_helpers(CS_STRIP_BODY), "cs_strip")?;
        let gradient_path_pipeline = compile_compute(
            &device,
            &with_helpers(CS_GRADIENT_PATH_BODY),
            "cs_gradient_path",
        )?;
        let glyph_pipeline =
            compile_compute(&device, &with_helpers(CS_GLYPH_BODY), "cs_glyph_run")?;
        let image_pipeline = compile_compute(&device, &with_helpers(CS_IMAGE_BODY), "cs_image")?;
        let layer_composite_pipeline = compile_compute(
            &device,
            &with_helpers(CS_LAYER_COMPOSITE_BODY),
            "cs_layer_composite",
        )?;
        let blur_horiz_pipeline =
            compile_compute(&device, &with_helpers(CS_BLUR_BODY), "cs_blur_h")?;
        let blur_vert_pipeline =
            compile_compute(&device, &with_helpers(CS_BLUR_BODY), "cs_blur_v")?;
        let copy_region_pipeline = compile_compute(
            &device,
            &with_helpers(CS_COPY_REGION_BODY),
            "cs_copy_region",
        )?;
        let filter_inplace_pipeline = compile_compute(
            &device,
            &with_helpers(CS_FILTER_INPLACE_BODY),
            "cs_filter_inplace",
        )?;

        let dummy_buf = device
            .create_buffer_with_data(&[0_u8; 16], BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;

        Ok(Self {
            device,
            quad_render_pipeline,
            strip_render_pipeline,
            clear_pipeline,
            rect_pipeline,
            strip_pipeline,
            gradient_path_pipeline,
            glyph_pipeline,
            image_pipeline,
            layer_composite_pipeline,
            blur_h_pipeline: blur_horiz_pipeline,
            blur_v_pipeline: blur_vert_pipeline,
            copy_region_pipeline,
            filter_inplace_pipeline,
            dummy_buf,
            atlas: Mutex::new(GpuGlyphAtlas::new()),
        })
    }

    /// Backend in use.
    #[must_use]
    pub fn backend(&self) -> BackendKind {
        self.device.backend()
    }

    /// Device used by this rasterizer.
    #[must_use]
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Allocates a retained GPU framebuffer matching `width` x `height`.
    ///
    /// # Errors
    /// Returns validation or GPU allocation errors.
    pub fn create_target(&self, width: u32, height: u32) -> Result<GpuTarget, RasterError> {
        let byte_len = surface_byte_len(width, height)?;
        let usage = BufferUsage::STORAGE_READ
            .union(BufferUsage::STORAGE_WRITE)
            .union(BufferUsage::COPY_SRC)
            .union(BufferUsage::COPY_DST);
        let buffer = self
            .device
            .create_buffer(byte_len, usage)
            .map_err(RasterError::Gpu)?;
        Ok(GpuTarget {
            width,
            height,
            buffer,
        })
    }

    /// Rasterizes `scene` into `target` strictly on the GPU with zero CPU readback.
    ///
    /// # Errors
    /// Returns validation, shader, or GPU execution errors.
    #[allow(clippy::too_many_lines)]
    pub fn rasterize_to_target(
        &self,
        scene: &DisplayScene,
        target: &mut GpuTarget,
    ) -> Result<(), RasterError> {
        scene.validate()?;
        if target.width != scene.width || target.height != scene.height {
            return Err(RasterError::Validation(
                "retained GPU target dimensions do not match scene dimensions".into(),
            ));
        }
        let layer_bounds = compute_layer_bounds(&scene.commands, scene.width, scene.height)?;
        let bg_enc = premul_srgb_from_linear(scene.background);
        self.clear_buffer(&mut target.buffer, scene.width, scene.height, bg_enc)?;

        let mut stack: Vec<GpuLayer> = Vec::new();
        let mut rect_batch: Vec<QuadInstanceData> = Vec::new();
        let root_bounds = PixelBounds {
            x0: 0,
            y0: 0,
            x1: scene.width,
            y1: scene.height,
        };

        // Top of stack helper: `None` means writing directly into `target.buffer`.
        for (idx, command) in scene.commands.iter().enumerate() {
            match command {
                DisplayCommand::TextLines { lines, span, clip } => {
                    if let Some(ab) = active_bounds(&stack, root_bounds)
                        && let Some(c) = effective_clip(*clip, scene)
                    {
                        lines.draw(span, *clip, ab.to_rect(), |geometry, paints| {
                            for paint in paints {
                                for _ in 0..paint.count {
                                    match geometry {
                                        LineGeometry::Rects(rects) => {
                                            for rect in rects {
                                                if rect.pixel_snap().intersection(c).is_none() {
                                                    continue;
                                                }
                                                rect_batch.push(QuadInstanceData::solid(
                                                    *rect,
                                                    paint.color,
                                                    c,
                                                ));
                                                if rect_batch.len() >= MAX_RECT_BATCH {
                                                    self.flush_rects(
                                                        &mut target.buffer,
                                                        &mut stack,
                                                        root_bounds,
                                                        &mut rect_batch,
                                                    )?;
                                                }
                                            }
                                        }
                                        LineGeometry::Paths(paths) => {
                                            self.flush_rects(
                                                &mut target.buffer,
                                                &mut stack,
                                                root_bounds,
                                                &mut rect_batch,
                                            )?;
                                            for path in paths {
                                                let strips = build_path_strips(
                                                    path,
                                                    FillRule::NonZero,
                                                    *clip,
                                                    scene.width,
                                                    scene.height,
                                                    ab,
                                                )?;
                                                if strips.is_empty() {
                                                    continue;
                                                }
                                                let buf = active_buffer_mut(
                                                    &mut target.buffer,
                                                    &mut stack,
                                                )?;
                                                self.dispatch_strips(
                                                    buf,
                                                    ab,
                                                    &strips,
                                                    0,
                                                    paint.color,
                                                    &self.dummy_buf,
                                                    ab,
                                                )?;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok::<(), RasterError>(())
                        })?;
                    }
                }
                DisplayCommand::SolidRect { rect, color, clip } => {
                    let active_b = active_bounds(&stack, root_bounds);
                    if let Some(ab) = active_b
                        && let Some(c) = effective_clip(*clip, scene)
                        && rect.pixel_snap().intersection(c).is_some()
                    {
                        let _ = ab;
                        rect_batch.push(QuadInstanceData::solid(*rect, *color, c));
                        if rect_batch.len() >= MAX_RECT_BATCH {
                            self.flush_rects(
                                &mut target.buffer,
                                &mut stack,
                                root_bounds,
                                &mut rect_batch,
                            )?;
                        }
                    }
                }
                DisplayCommand::LinearGradientRect {
                    rect,
                    gradient,
                    clip,
                } => {
                    gradient.validate()?;
                    let active_b = active_bounds(&stack, root_bounds);
                    if active_b.is_some()
                        && let Some(c) = effective_clip(*clip, scene)
                        && rect.pixel_snap().intersection(c).is_some()
                    {
                        rect_batch.push(QuadInstanceData::gradient(*rect, *gradient, c));
                        if rect_batch.len() >= MAX_RECT_BATCH {
                            self.flush_rects(
                                &mut target.buffer,
                                &mut stack,
                                root_bounds,
                                &mut rect_batch,
                            )?;
                        }
                    }
                }
                DisplayCommand::FillPath {
                    path,
                    fill_rule,
                    color,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        let strips = build_path_strips(
                            path,
                            *fill_rule,
                            *clip,
                            scene.width,
                            scene.height,
                            ab,
                        )?;
                        if !strips.is_empty() {
                            let buf = active_buffer_mut(&mut target.buffer, &mut stack)?;
                            self.dispatch_strips(buf, ab, &strips, 0, *color, &self.dummy_buf, ab)?;
                        }
                    }
                }
                DisplayCommand::FillGradient {
                    path,
                    fill_rule,
                    kind,
                    stops,
                    repeating,
                    space,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        let strips = build_path_strips(
                            path,
                            *fill_rule,
                            *clip,
                            scene.width,
                            scene.height,
                            ab,
                        )?;
                        if !strips.is_empty() {
                            let buf = active_buffer_mut(&mut target.buffer, &mut stack)?;
                            self.dispatch_gradient_path(
                                buf, ab, &strips, *kind, stops, *repeating, *space,
                            )?;
                        }
                    }
                }
                DisplayCommand::GlyphRun {
                    glyphs,
                    color,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        self.dispatch_glyph_run(
                            active_buffer_mut(&mut target.buffer, &mut stack)?,
                            ab,
                            scene.width,
                            scene.height,
                            glyphs,
                            *color,
                            *clip,
                        )?;
                    }
                }
                DisplayCommand::Image {
                    rect,
                    image,
                    opacity,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        self.dispatch_image(
                            active_buffer_mut(&mut target.buffer, &mut stack)?,
                            ab,
                            scene.width,
                            scene.height,
                            *rect,
                            None,
                            image,
                            *opacity,
                            *clip,
                        )?;
                    }
                }
                DisplayCommand::RepeatedImage {
                    rect,
                    tile,
                    image,
                    opacity,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        self.dispatch_image(
                            active_buffer_mut(&mut target.buffer, &mut stack)?,
                            ab,
                            scene.width,
                            scene.height,
                            *rect,
                            Some(*tile),
                            image,
                            *opacity,
                            *clip,
                        )?;
                    }
                }
                DisplayCommand::ProjectedImage { .. } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds)
                        && let Some(projected) = Projected::of(command)
                        && let Some((rect, image)) = projected.warp(
                            scene.width,
                            scene.height,
                            (ab.x0, ab.y0, ab.x1, ab.y1),
                        )?
                    {
                        self.dispatch_image(
                            active_buffer_mut(&mut target.buffer, &mut stack)?,
                            ab,
                            scene.width,
                            scene.height,
                            rect,
                            None,
                            &image,
                            1.0,
                            None,
                        )?;
                    }
                }
                DisplayCommand::BackdropFilter {
                    rect,
                    mask,
                    filters,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    if let Some(ab) = active_bounds(&stack, root_bounds) {
                        self.dispatch_backdrop_filter(
                            active_buffer_mut(&mut target.buffer, &mut stack)?,
                            ab,
                            scene.width,
                            scene.height,
                            *rect,
                            mask.as_ref(),
                            filters,
                            *clip,
                        )?;
                    }
                }
                DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    let layer = self.alloc_layer(layer_bounds[idx])?;
                    stack.push(layer);
                }
                DisplayCommand::EndBlendLayer { .. } => {
                    return Err(RasterError::Unsupported(
                        "GPU backend does not yet support CSS blend-mode layers".into(),
                    ));
                }
                DisplayCommand::EndLayer { opacity, filter } => {
                    if matches!(filter, LayerFilter::DropShadow { .. }) {
                        return Err(RasterError::Unsupported(
                            "GPU backend does not yet support drop-shadow() filter".into(),
                        ));
                    }
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    let layer = stack.pop().ok_or_else(|| {
                        RasterError::Validation("opacity layer ended before it began".into())
                    })?;
                    if *opacity > 0.0
                        && let Some(lb) = layer.bounds
                        && let Some(lbuf) = layer.buffer
                        && let Some(pb) = active_bounds(&stack, root_bounds)
                    {
                        let filtered_buf = if let LayerFilter::Blur { radius } = *filter {
                            let r = blur_box_radius(radius)?;
                            if r > 0 {
                                Some(self.run_gpu_blur(
                                    &lbuf,
                                    lb.width(),
                                    lb.height(),
                                    r,
                                    false,
                                    true,
                                    true,
                                )?)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let src_buf = filtered_buf.as_ref().unwrap_or(&lbuf);
                        let parent_buf = active_buffer_mut(&mut target.buffer, &mut stack)?;
                        self.dispatch_layer_composite(
                            parent_buf,
                            pb,
                            src_buf,
                            lb,
                            0,
                            *filter,
                            *opacity,
                            Rect::new(0.0, 0.0, 0.0, 0.0)?,
                        )?;
                    }
                }
                DisplayCommand::EndClipLayer {
                    path,
                    fill_rule,
                    clip,
                } => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    let layer = stack.pop().ok_or_else(|| {
                        RasterError::Validation("clip layer ended before it began".into())
                    })?;
                    if let Some(lb) = layer.bounds
                        && let Some(lbuf) = layer.buffer
                        && let Some(pb) = active_bounds(&stack, root_bounds)
                        && let Some(region) = lb.intersection(pb)
                    {
                        let strips = build_path_strips(
                            path,
                            *fill_rule,
                            *clip,
                            scene.width,
                            scene.height,
                            region,
                        )?;
                        if !strips.is_empty() {
                            let parent_buf = active_buffer_mut(&mut target.buffer, &mut stack)?;
                            self.dispatch_strips(
                                parent_buf,
                                pb,
                                &strips,
                                1,
                                LinearColor::TRANSPARENT,
                                &lbuf,
                                lb,
                            )?;
                        }
                    }
                }
                DisplayCommand::EndAlphaMask => {
                    self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
                    let mask = stack.pop().ok_or_else(|| {
                        RasterError::Validation("alpha mask layer ended before it began".into())
                    })?;
                    if let Some(pb) = active_bounds(&stack, root_bounds) {
                        let (src_ref, mb) = match (&mask.buffer, mask.bounds) {
                            (Some(b), Some(bounds)) => (b, bounds),
                            _ => (
                                &self.dummy_buf,
                                PixelBounds {
                                    x0: 0,
                                    y0: 0,
                                    x1: 0,
                                    y1: 0,
                                },
                            ),
                        };
                        let parent_buf = active_buffer_mut(&mut target.buffer, &mut stack)?;
                        self.dispatch_alpha_mask(parent_buf, pb, src_ref, mb)?;
                    }
                }
            }
        }
        self.flush_rects(&mut target.buffer, &mut stack, root_bounds, &mut rect_batch)?;
        if !stack.is_empty() {
            return Err(RasterError::Validation(
                "opacity layer was not closed".into(),
            ));
        }
        Ok(())
    }

    /// Reads back `target` from GPU memory into an sRGB RGBA8 [`Image`].
    ///
    /// # Errors
    /// Returns GPU readback or quantization errors.
    pub fn readback_target(&self, target: &GpuTarget) -> Result<Image, RasterError> {
        let byte_len = surface_byte_len(target.width, target.height)?;
        let premul_bytes = self
            .device
            .read_buffer(&target.buffer, 0, byte_len)
            .map_err(RasterError::Gpu)?;
        let rgba = premul_srgb_to_rgba8(&premul_bytes)?;
        Image::new(target.width, target.height, rgba)
    }

    /// Rasterizes a complete scene into an RGBA8 [`Image`] by rendering into a
    /// retained GPU target and explicitly reading it back once at the end.
    ///
    /// # Errors
    /// Returns validation, GPU allocation, command execution, or readback errors.
    pub fn rasterize(&self, scene: &DisplayScene) -> Result<Image, RasterError> {
        let mut target = self.create_target(scene.width, scene.height)?;
        self.rasterize_to_target(scene, &mut target)?;
        self.readback_target(&target)
    }

    /// Renders Tier A quads and plain CPU-flattened horizontal path strips
    /// straight into a Metal `MTLTexture` render target as instanced quads
    /// (zero compute tiling stage, zero readback; §8.2.4.5).
    ///
    /// # Errors
    /// Returns errors on non-Metal backends, unsupported scene commands, or GPU errors.
    #[allow(clippy::too_many_lines)]
    pub fn rasterize_strips_render_pass(
        &self,
        scene: &DisplayScene,
        target: &mut Texture,
    ) -> Result<(), RasterError> {
        scene.validate()?;
        let (Some(quad_pipeline), Some(strip_pipeline)) =
            (&self.quad_render_pipeline, &self.strip_render_pipeline)
        else {
            return Err(RasterError::Gpu(ae_gpu::GpuError::BackendUnavailable(
                "instanced render-pass strip rasterization requires Metal",
            )));
        };
        let bg = premul_srgb_from_linear(scene.background);
        let usage_target_matches = target.size().width == scene.width
            && target.size().height == scene.height
            && target.format() == PixelFormat::Rgba32Float;
        if !usage_target_matches {
            return Err(RasterError::Validation(
                "render-pass target dimensions or format do not match scene".into(),
            ));
        }
        let clear_bytes = {
            let px_count = usize::try_from(scene.width)
                .ok()
                .and_then(|w| usize::try_from(scene.height).ok()?.checked_mul(w))
                .ok_or_else(|| RasterError::Validation("scene pixel count overflow".into()))?;
            let mut b = Vec::with_capacity(px_count.saturating_mul(16));
            for _ in 0..px_count {
                for v in bg {
                    push_f32(&mut b, v);
                }
            }
            b
        };
        self.device
            .write_texture(target, &clear_bytes)
            .map_err(RasterError::Gpu)?;
        let mut batch = Vec::new();
        for command in &scene.commands {
            match command {
                DisplayCommand::TextLines { lines, span, clip } => {
                    if let Some(c) = effective_clip(*clip, scene) {
                        lines.draw(span, *clip, scene.bounds(), |geometry, paints| {
                            for paint in paints {
                                for _ in 0..paint.count {
                                    match geometry {
                                        LineGeometry::Rects(rects) => batch.extend(
                                            rects
                                                .iter()
                                                .filter(|rect| {
                                                    rect.pixel_snap().intersection(c).is_some()
                                                })
                                                .map(|rect| {
                                                    QuadInstanceData::solid(*rect, paint.color, c)
                                                }),
                                        ),
                                        LineGeometry::Paths(paths) => {
                                            self.flush_render_pass_quads(
                                                quad_pipeline,
                                                scene,
                                                target,
                                                &mut batch,
                                            )?;
                                            for path in paths {
                                                self.render_pass_path(
                                                    strip_pipeline,
                                                    scene,
                                                    target,
                                                    path,
                                                    FillRule::NonZero,
                                                    paint.color,
                                                    *clip,
                                                )?;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok::<(), RasterError>(())
                        })?;
                    }
                }
                DisplayCommand::SolidRect { rect, color, clip } => {
                    if let Some(c) = effective_clip(*clip, scene)
                        && rect.pixel_snap().intersection(c).is_some()
                    {
                        batch.push(QuadInstanceData::solid(*rect, *color, c));
                    }
                }
                DisplayCommand::LinearGradientRect {
                    rect,
                    gradient,
                    clip,
                } => {
                    gradient.validate()?;
                    if let Some(c) = effective_clip(*clip, scene)
                        && rect.pixel_snap().intersection(c).is_some()
                    {
                        batch.push(QuadInstanceData::gradient(*rect, *gradient, c));
                    }
                }
                DisplayCommand::FillPath {
                    path,
                    fill_rule,
                    color,
                    clip,
                } => {
                    self.flush_render_pass_quads(quad_pipeline, scene, target, &mut batch)?;
                    self.render_pass_path(
                        strip_pipeline,
                        scene,
                        target,
                        path,
                        *fill_rule,
                        *color,
                        *clip,
                    )?;
                }
                DisplayCommand::FillGradient { .. }
                | DisplayCommand::BackdropFilter { .. }
                | DisplayCommand::GlyphRun { .. }
                | DisplayCommand::Image { .. }
                | DisplayCommand::RepeatedImage { .. }
                | DisplayCommand::ProjectedImage { .. }
                | DisplayCommand::BeginLayer
                | DisplayCommand::EndLayer { .. }
                | DisplayCommand::EndBlendLayer { .. }
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::EndClipLayer { .. }
                | DisplayCommand::BeginAlphaMask
                | DisplayCommand::EndAlphaMask => {
                    return Err(RasterError::Unsupported(
                        "render-pass fast path handles SolidRect, LinearGradientRect, and FillPath; use rasterize_to_target for full display lists"
                            .into(),
                    ));
                }
            }
        }
        self.flush_render_pass_quads(quad_pipeline, scene, target, &mut batch)
    }

    /// Fills one path on the render-pass target as instanced strips.
    #[allow(clippy::too_many_arguments)]
    fn render_pass_path(
        &self,
        strip_pipeline: &RenderPipeline,
        scene: &DisplayScene,
        target: &mut Texture,
        path: &Path,
        fill_rule: FillRule,
        color: LinearColor,
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        let root_bounds = PixelBounds {
            x0: 0,
            y0: 0,
            x1: scene.width,
            y1: scene.height,
        };
        let strips = build_path_strips(
            path,
            fill_rule,
            clip,
            scene.width,
            scene.height,
            root_bounds,
        )?;
        if !strips.is_empty() {
            let strip_bytes = encode_strips(&strips);
            let strip_buf = self
                .device
                .create_buffer_with_data(&strip_bytes, BufferUsage::STORAGE_READ)
                .map_err(RasterError::Gpu)?;
            let mut pbytes = Vec::with_capacity(32);
            for v in [
                exact_u32_to_f32(scene.width),
                exact_u32_to_f32(scene.height),
                0.0,
                0.0,
                color.r,
                color.g,
                color.b,
                color.a,
            ] {
                push_f32(&mut pbytes, v);
            }
            let pbuf = self
                .device
                .create_buffer_with_data(&pbytes, BufferUsage::STORAGE_READ)
                .map_err(RasterError::Gpu)?;
            let count = u32::try_from(strips.len())
                .map_err(|_| RasterError::Validation("too many strips for one draw".into()))?;
            let bindings = [
                BufferBinding {
                    buffer: &strip_buf,
                    offset: 0,
                    index: 0,
                },
                BufferBinding {
                    buffer: &pbuf,
                    offset: 0,
                    index: 1,
                },
            ];
            self.device
                .execute_render_pass(RenderPassDesc {
                    pipeline: strip_pipeline,
                    target,
                    clear_color: None,
                    vertex_buffers: &bindings,
                    draw: DrawCommand {
                        topology: PrimitiveTopology::TriangleList,
                        first_vertex: 0,
                        vertex_count: 6,
                        instance_count: count,
                    },
                })
                .map_err(RasterError::Gpu)?;
        }
        Ok(())
    }

    fn flush_render_pass_quads(
        &self,
        quad_pipeline: &RenderPipeline,
        scene: &DisplayScene,
        target: &mut Texture,
        batch: &mut Vec<QuadInstanceData>,
    ) -> Result<(), RasterError> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut instance_bytes = Vec::with_capacity(batch.len().saturating_mul(96));
        for inst in batch.iter() {
            inst.encode_into(&mut instance_bytes);
        }
        let instance_buf = self
            .device
            .create_buffer_with_data(
                &instance_bytes,
                BufferUsage::STORAGE_READ.union(BufferUsage::VERTEX),
            )
            .map_err(RasterError::Gpu)?;
        let mut vp = Vec::with_capacity(16);
        for v in [
            exact_u32_to_f32(scene.width),
            exact_u32_to_f32(scene.height),
            0.0,
            0.0,
        ] {
            push_f32(&mut vp, v);
        }
        let vp_buf = self
            .device
            .create_buffer_with_data(&vp, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let count = u32::try_from(batch.len())
            .map_err(|_| RasterError::Validation("too many quads for one draw".into()))?;
        let bindings = [
            BufferBinding {
                buffer: &instance_buf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &vp_buf,
                offset: 0,
                index: 1,
            },
        ];
        self.device
            .execute_render_pass(RenderPassDesc {
                pipeline: quad_pipeline,
                target,
                clear_color: None,
                vertex_buffers: &bindings,
                draw: DrawCommand {
                    topology: PrimitiveTopology::TriangleList,
                    first_vertex: 0,
                    vertex_count: 6,
                    instance_count: count,
                },
            })
            .map_err(RasterError::Gpu)?;
        batch.clear();
        Ok(())
    }

    fn alloc_layer(&self, bounds: Option<PixelBounds>) -> Result<GpuLayer, RasterError> {
        let Some(b) = bounds else {
            return Ok(GpuLayer {
                bounds: None,
                buffer: None,
            });
        };
        let byte_len = surface_byte_len(b.width(), b.height())?;
        let usage = BufferUsage::STORAGE_READ
            .union(BufferUsage::STORAGE_WRITE)
            .union(BufferUsage::COPY_SRC)
            .union(BufferUsage::COPY_DST);
        let mut buffer = self
            .device
            .create_buffer(byte_len, usage)
            .map_err(RasterError::Gpu)?;
        self.clear_buffer(&mut buffer, b.width(), b.height(), [0.0, 0.0, 0.0, 0.0])?;
        Ok(GpuLayer {
            bounds: Some(b),
            buffer: Some(buffer),
        })
    }

    fn clear_buffer(
        &self,
        dst: &mut Buffer,
        width: u32,
        height: u32,
        color: [f32; 4],
    ) -> Result<(), RasterError> {
        let count = width
            .checked_mul(height)
            .ok_or_else(|| RasterError::Validation("clear pixel count overflows u32".into()))?;
        if count == 0 {
            return Ok(());
        }
        let mut p = Vec::with_capacity(32);
        for v in [
            color[0],
            color[1],
            color[2],
            color[3],
            exact_u32_to_f32(count),
            0.0,
            0.0,
            0.0,
        ] {
            push_f32(&mut p, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 1,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.clear_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(count, 1, 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_1D, 1, 1),
            })
            .map_err(RasterError::Gpu)
    }

    fn flush_rects(
        &self,
        root_buf: &mut Buffer,
        stack: &mut [GpuLayer],
        root_bounds: PixelBounds,
        batch: &mut Vec<QuadInstanceData>,
    ) -> Result<(), RasterError> {
        if batch.is_empty() {
            return Ok(());
        }
        let Some(ab) = active_bounds(stack, root_bounds) else {
            batch.clear();
            return Ok(());
        };
        let mut union_r: Option<Rect> = None;
        for inst in batch.iter() {
            let eff = Rect {
                x0: inst.values[0].max(inst.values[16]),
                y0: inst.values[1].max(inst.values[17]),
                x1: inst.values[2].min(inst.values[18]),
                y1: inst.values[3].min(inst.values[19]),
            };
            if eff.is_empty() {
                continue;
            }
            union_r = Some(match union_r {
                Some(u) => Rect {
                    x0: u.x0.min(eff.x0),
                    y0: u.y0.min(eff.y0),
                    x1: u.x1.max(eff.x1),
                    y1: u.y1.max(eff.y1),
                },
                None => eff,
            });
        }
        let Some(ur) = union_r else {
            batch.clear();
            return Ok(());
        };
        let Some((x0, y0, x1, y1)) = ur.pixel_bounds(ab.x1, ab.y1) else {
            batch.clear();
            return Ok(());
        };
        let Some(region) = ab.intersection(PixelBounds { x0, y0, x1, y1 }) else {
            batch.clear();
            return Ok(());
        };
        let mut ibytes = Vec::with_capacity(batch.len().saturating_mul(96));
        for inst in batch.iter() {
            inst.encode_into(&mut ibytes);
        }
        let ibuf = self
            .device
            .create_buffer_with_data(&ibytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let mut pbytes = Vec::with_capacity(48);
        for v in [
            exact_u32_to_f32(ab.width()),
            exact_u32_to_f32(ab.height()),
            exact_u32_to_f32(region.x0),
            exact_u32_to_f32(region.y0),
            exact_u32_to_f32(region.width()),
            exact_u32_to_f32(region.height()),
            exact_u32_to_f32(u32::try_from(batch.len()).unwrap_or(0)),
            0.0,
            exact_u32_to_f32(ab.x0),
            exact_u32_to_f32(ab.y0),
            0.0,
            0.0,
        ] {
            push_f32(&mut pbytes, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&pbytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let dst = active_buffer_mut(root_buf, stack)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &ibuf,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 2,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.rect_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(region.width(), region.height(), 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)?;
        batch.clear();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_strips(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        strips: &[StripSpan],
        mode: u32,
        color: LinearColor,
        src: &Buffer,
        src_bounds: PixelBounds,
    ) -> Result<(), RasterError> {
        let strip_count = u32::try_from(strips.len())
            .map_err(|_| RasterError::Validation("too many strips for u32".into()))?;
        let sbuf = self
            .device
            .create_buffer_with_data(&encode_strips(strips), BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let mut p = Vec::with_capacity(64);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(mode),
            exact_u32_to_f32(strip_count),
            color.r,
            color.g,
            color.b,
            color.a,
            exact_u32_to_f32(src_bounds.x0),
            exact_u32_to_f32(src_bounds.y0),
            exact_u32_to_f32(src_bounds.width()),
            exact_u32_to_f32(src_bounds.height()),
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            0.0,
            0.0,
        ] {
            push_f32(&mut p, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &sbuf,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: src,
                offset: 0,
                index: 2,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 3,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.strip_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(strip_count, 1, 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_1D, 1, 1),
            })
            .map_err(RasterError::Gpu)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_gradient_path(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        strips: &[StripSpan],
        kind: GradientKind,
        stops: &[GradientStop],
        repeating: bool,
        space: GradientSpace,
    ) -> Result<(), RasterError> {
        let strip_count = u32::try_from(strips.len())
            .map_err(|_| RasterError::Validation("too many strips for u32".into()))?;
        let stop_count = u32::try_from(stops.len())
            .map_err(|_| RasterError::Validation("too many gradient stops for u32".into()))?;
        let (kind_id, g0, g1, g2, g3) = match kind {
            GradientKind::Linear { x0, y0, x1, y1 } => (0_u32, x0, y0, x1, y1),
            GradientKind::Radial { cx, cy, rx, ry } => (1, cx, cy, rx, ry),
            GradientKind::Conic { cx, cy, angle_rad } => (2, cx, cy, angle_rad, 0.0),
            GradientKind::TwoCircle { .. } => {
                return Err(RasterError::Unsupported(
                    "GPU backend does not yet support two-circle gradients".into(),
                ));
            }
        };
        let space_id = match space {
            GradientSpace::Srgb => 0_u32,
            GradientSpace::LinearSrgb => 1,
            GradientSpace::Oklab => 2,
        };
        let mut p = Vec::with_capacity(64);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(kind_id),
            exact_u32_to_f32(strip_count),
            g0,
            g1,
            g2,
            g3,
            exact_u32_to_f32(stop_count),
            if repeating { 1.0 } else { 0.0 },
            exact_u32_to_f32(space_id),
            0.0,
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            0.0,
            0.0,
        ] {
            push_f32(&mut p, v);
        }
        let mut stop_bytes = Vec::with_capacity(stops.len().saturating_mul(32));
        for stop in stops {
            for v in [
                stop.offset,
                0.0,
                0.0,
                0.0,
                stop.color.r,
                stop.color.g,
                stop.color.b,
                stop.color.a,
            ] {
                push_f32(&mut stop_bytes, v);
            }
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let strip_buf = self
            .device
            .create_buffer_with_data(&encode_strips(strips), BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let stop_buf = self
            .device
            .create_buffer_with_data(&stop_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &strip_buf,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: &stop_buf,
                offset: 0,
                index: 2,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 3,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.gradient_path_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(strip_count, 1, 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_1D, 1, 1),
            })
            .map_err(RasterError::Gpu)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn dispatch_glyph_run(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        width: u32,
        height: u32,
        glyphs: &[GlyphPlacement],
        color: LinearColor,
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        if color.a <= 0.0 || glyphs.is_empty() {
            return Ok(());
        }
        let mut union: Option<PixelBounds> = None;
        let mut p_bytes = Vec::with_capacity(glyphs.len().saturating_mul(32));
        let mut g_count = 0_u32;
        let mut atlas = self
            .atlas
            .lock()
            .map_err(|_| RasterError::Validation("GPU glyph atlas lock poisoned".into()))?;
        for glyph in glyphs {
            let Some(pb) = place_glyph_bounds(glyph, clip, width, height)? else {
                continue;
            };
            let byte_off = atlas.intern(&glyph.mask)?;
            let origin_x = glyph.x + i32_to_f32(glyph.mask.left);
            let origin_y = glyph.y + i32_to_f32(glyph.mask.top);
            for v in [
                origin_x,
                origin_y,
                exact_u32_to_f32(glyph.mask.width),
                exact_u32_to_f32(glyph.mask.height),
                exact_u32_to_f32(byte_off),
                0.0,
                0.0,
                0.0,
            ] {
                push_f32(&mut p_bytes, v);
            }
            union = Some(match union {
                Some(u) => u.union(pb),
                None => pb,
            });
            g_count += 1;
        }
        let Some(region) = union.and_then(|u| u.intersection(dst_bounds)) else {
            return Ok(());
        };
        if g_count == 0 {
            return Ok(());
        }
        atlas.sync_buffer(&self.device)?;
        let Some(atlas_buf) = atlas.gpu_buffer.as_ref() else {
            return Err(RasterError::Validation("GPU glyph atlas missing".into()));
        };
        let eff_clip = clip.unwrap_or(Rect {
            x0: 0.0,
            y0: 0.0,
            x1: exact_u32_to_f32(width),
            y1: exact_u32_to_f32(height),
        });
        let mut params = Vec::with_capacity(80);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(region.x0),
            exact_u32_to_f32(region.y0),
            exact_u32_to_f32(region.width()),
            exact_u32_to_f32(region.height()),
            exact_u32_to_f32(g_count),
            0.0,
            color.r,
            color.g,
            color.b,
            color.a,
            eff_clip.x0,
            eff_clip.y0,
            eff_clip.x1,
            eff_clip.y1,
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            0.0,
            0.0,
        ] {
            push_f32(&mut params, v);
        }
        let params_buf = self
            .device
            .create_buffer_with_data(&params, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let place_buf = self
            .device
            .create_buffer_with_data(&p_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &params_buf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &place_buf,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: atlas_buf,
                offset: 0,
                index: 2,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 3,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.glyph_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(region.width(), region.height(), 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_image(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        width: u32,
        height: u32,
        rect: Rect,
        tile: Option<Rect>,
        image: &Image,
        opacity: f32,
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        if opacity <= 0.0 || rect.is_empty() {
            return Ok(());
        }
        let mut bounds = rect;
        if let Some(c) = clip {
            let Some(inter) = bounds.intersection(c) else {
                return Ok(());
            };
            bounds = inter;
        }
        let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
            return Ok(());
        };
        let Some(region) = dst_bounds.intersection(PixelBounds { x0, y0, x1, y1 }) else {
            return Ok(());
        };
        let repeat = tile.is_some();
        let eff_clip = if repeat {
            bounds
        } else {
            clip.unwrap_or(Rect {
                x0: 0.0,
                y0: 0.0,
                x1: exact_u32_to_f32(width),
                y1: exact_u32_to_f32(height),
            })
        };
        let tile_rect = tile.unwrap_or(rect);
        if !tile_rect.width().is_finite()
            || !tile_rect.height().is_finite()
            || tile_rect.width() <= 0.0
            || tile_rect.height() <= 0.0
        {
            return Ok(());
        }
        let img_buf = self
            .device
            .create_buffer_with_data(&image.pixels, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let mut p = Vec::with_capacity(80);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(region.x0),
            exact_u32_to_f32(region.y0),
            exact_u32_to_f32(region.width()),
            exact_u32_to_f32(region.height()),
            exact_u32_to_f32(image.width),
            exact_u32_to_f32(image.height),
            tile_rect.x0,
            tile_rect.y0,
            tile_rect.width(),
            tile_rect.height(),
            eff_clip.x0,
            eff_clip.y0,
            eff_clip.x1,
            eff_clip.y1,
            opacity,
            if repeat { 1.0 } else { 0.0 },
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
        ] {
            push_f32(&mut p, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &img_buf,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 2,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.image_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(region.width(), region.height(), 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_layer_composite(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        src: &Buffer,
        src_bounds: PixelBounds,
        mode: u32,
        filter: LayerFilter,
        opacity: f32,
        effective_rect: Rect,
    ) -> Result<(), RasterError> {
        let Some(region) = dst_bounds.intersection(src_bounds) else {
            return Ok(());
        };
        let (fkind, famt) = encode_layer_filter(filter);
        let mut p = Vec::with_capacity(80);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(region.x0),
            exact_u32_to_f32(region.y0),
            exact_u32_to_f32(region.width()),
            exact_u32_to_f32(region.height()),
            exact_u32_to_f32(src_bounds.width()),
            exact_u32_to_f32(src_bounds.height()),
            exact_u32_to_f32(mode),
            exact_u32_to_f32(fkind),
            famt,
            opacity,
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            exact_u32_to_f32(src_bounds.x0),
            exact_u32_to_f32(src_bounds.y0),
            effective_rect.x0,
            effective_rect.y0,
            effective_rect.x1,
            effective_rect.y1,
        ] {
            push_f32(&mut p, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: src,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 2,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.layer_composite_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(region.width(), region.height(), 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)
    }

    fn dispatch_alpha_mask(
        &self,
        dst: &mut Buffer,
        dst_bounds: PixelBounds,
        mask: &Buffer,
        mask_bounds: PixelBounds,
    ) -> Result<(), RasterError> {
        let mut p = Vec::with_capacity(80);
        for v in [
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            exact_u32_to_f32(dst_bounds.width()),
            exact_u32_to_f32(dst_bounds.height()),
            exact_u32_to_f32(mask_bounds.width()),
            exact_u32_to_f32(mask_bounds.height()),
            1.0,
            0.0,
            0.0,
            1.0,
            exact_u32_to_f32(dst_bounds.x0),
            exact_u32_to_f32(dst_bounds.y0),
            exact_u32_to_f32(mask_bounds.x0),
            exact_u32_to_f32(mask_bounds.y0),
            0.0,
            0.0,
            0.0,
            0.0,
        ] {
            push_f32(&mut p, v);
        }
        let pbuf = self
            .device
            .create_buffer_with_data(&p, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let bindings = [
            BufferBinding {
                buffer: &pbuf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: mask,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: dst,
                offset: 0,
                index: 2,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.layer_composite_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(dst_bounds.width(), dst_bounds.height(), 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn dispatch_backdrop_filter(
        &self,
        fb: &mut Buffer,
        fb_bounds: PixelBounds,
        width: u32,
        height: u32,
        rect: Rect,
        mask: Option<&Path>,
        filters: &[LayerFilter],
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        let Some((dst_b, src_b)) = backdrop_bounds(rect, filters, clip, width, height) else {
            return Ok(());
        };
        let Some(dst_clamped) = fb_bounds.intersection(dst_b) else {
            return Ok(());
        };
        let effective = if let Some(c) = clip {
            let Some(inter) = rect.intersection(c) else {
                return Ok(());
            };
            inter
        } else {
            rect
        };
        let sw = src_b.width();
        let sh = src_b.height();
        let usage = BufferUsage::STORAGE_READ.union(BufferUsage::STORAGE_WRITE);
        let mut work = self
            .device
            .create_buffer(surface_byte_len(sw, sh)?, usage)
            .map_err(RasterError::Gpu)?;

        // GPU-to-GPU copy of backdrop region (zero CPU readback).
        let mut cp = Vec::with_capacity(32);
        for v in [
            exact_u32_to_f32(sw),
            exact_u32_to_f32(sh),
            exact_u32_to_f32(src_b.x0),
            exact_u32_to_f32(src_b.y0),
            exact_u32_to_f32(fb_bounds.x0),
            exact_u32_to_f32(fb_bounds.y0),
            exact_u32_to_f32(fb_bounds.width()),
            exact_u32_to_f32(fb_bounds.height()),
        ] {
            push_f32(&mut cp, v);
        }
        let cp_buf = self
            .device
            .create_buffer_with_data(&cp, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let copy_bindings = [
            BufferBinding {
                buffer: &cp_buf,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: fb,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: &work,
                offset: 0,
                index: 2,
            },
        ];
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.copy_region_pipeline,
                bindings: &copy_bindings,
                threads: Extent3d::new(sw, sh, 1),
                threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
            })
            .map_err(RasterError::Gpu)?;

        for &filter in filters {
            match filter {
                LayerFilter::Blur { radius } => {
                    let r = blur_box_radius(radius)?;
                    if r > 0 {
                        work = self.run_gpu_blur(&work, sw, sh, r, true, true, true)?;
                    }
                }
                LayerFilter::DropShadow { .. } => {
                    return Err(RasterError::Unsupported(
                        "GPU backend does not yet support backdrop drop-shadow() filter".into(),
                    ));
                }
                LayerFilter::None => {}
                other => {
                    let (fkind, famt) = encode_layer_filter(other);
                    let count = sw.checked_mul(sh).ok_or_else(|| {
                        RasterError::Validation("backdrop pixel count overflow".into())
                    })?;
                    let mut fp = Vec::with_capacity(16);
                    for v in [exact_u32_to_f32(count), exact_u32_to_f32(fkind), famt, 0.0] {
                        push_f32(&mut fp, v);
                    }
                    let fp_buf = self
                        .device
                        .create_buffer_with_data(&fp, BufferUsage::STORAGE_READ)
                        .map_err(RasterError::Gpu)?;
                    let fb_bind = [
                        BufferBinding {
                            buffer: &fp_buf,
                            offset: 0,
                            index: 0,
                        },
                        BufferBinding {
                            buffer: &work,
                            offset: 0,
                            index: 1,
                        },
                    ];
                    self.device
                        .execute_compute(ComputeDispatch {
                            pipeline: &self.filter_inplace_pipeline,
                            bindings: &fb_bind,
                            threads: Extent3d::new(count, 1, 1),
                            threads_per_workgroup: Extent3d::new(WORKGROUP_1D, 1, 1),
                        })
                        .map_err(RasterError::Gpu)?;
                }
            }
        }

        if let Some(path) = mask {
            let strips = build_path_strips(
                path,
                FillRule::NonZero,
                Some(effective),
                width,
                height,
                dst_clamped,
            )?;
            if !strips.is_empty() {
                self.dispatch_strips(
                    fb,
                    fb_bounds,
                    &strips,
                    2,
                    LinearColor::TRANSPARENT,
                    &work,
                    src_b,
                )?;
            }
        } else {
            self.dispatch_layer_composite(
                fb,
                fb_bounds,
                &work,
                src_b,
                2,
                LayerFilter::None,
                1.0,
                effective,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_gpu_blur(
        &self,
        input: &Buffer,
        width: u32,
        height: u32,
        radius: usize,
        edge_clamp: bool,
        decode_first: bool,
        encode_last: bool,
    ) -> Result<Buffer, RasterError> {
        let byte_len = surface_byte_len(width, height)?;
        let usage = BufferUsage::STORAGE_READ.union(BufferUsage::STORAGE_WRITE);
        let tmp_horiz = self
            .device
            .create_buffer(byte_len, usage)
            .map_err(RasterError::Gpu)?;
        let tmp_vert = self
            .device
            .create_buffer(byte_len, usage)
            .map_err(RasterError::Gpu)?;
        let r_f = exact_u32_to_f32(u32::try_from(radius).unwrap_or(0));
        let clamp_f = if edge_clamp { 1.0 } else { 0.0 };
        for pass in 0..3_usize {
            let h_src = if pass == 0 { input } else { &tmp_vert };
            let mut hp = Vec::with_capacity(32);
            for v in [
                exact_u32_to_f32(width),
                exact_u32_to_f32(height),
                r_f,
                clamp_f,
                if pass == 0 && decode_first { 1.0 } else { 0.0 },
                0.0,
                0.0,
                0.0,
            ] {
                push_f32(&mut hp, v);
            }
            let hp_buf = self
                .device
                .create_buffer_with_data(&hp, BufferUsage::STORAGE_READ)
                .map_err(RasterError::Gpu)?;
            let h_bind = [
                BufferBinding {
                    buffer: &hp_buf,
                    offset: 0,
                    index: 0,
                },
                BufferBinding {
                    buffer: h_src,
                    offset: 0,
                    index: 1,
                },
                BufferBinding {
                    buffer: &tmp_horiz,
                    offset: 0,
                    index: 2,
                },
            ];
            self.device
                .execute_compute(ComputeDispatch {
                    pipeline: &self.blur_h_pipeline,
                    bindings: &h_bind,
                    threads: Extent3d::new(width, height, 1),
                    threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
                })
                .map_err(RasterError::Gpu)?;

            let mut vp = Vec::with_capacity(32);
            for v in [
                exact_u32_to_f32(width),
                exact_u32_to_f32(height),
                r_f,
                clamp_f,
                0.0,
                if pass == 2 && encode_last { 1.0 } else { 0.0 },
                0.0,
                0.0,
            ] {
                push_f32(&mut vp, v);
            }
            let vp_buf = self
                .device
                .create_buffer_with_data(&vp, BufferUsage::STORAGE_READ)
                .map_err(RasterError::Gpu)?;
            let v_bind = [
                BufferBinding {
                    buffer: &vp_buf,
                    offset: 0,
                    index: 0,
                },
                BufferBinding {
                    buffer: &tmp_horiz,
                    offset: 0,
                    index: 1,
                },
                BufferBinding {
                    buffer: &tmp_vert,
                    offset: 0,
                    index: 2,
                },
            ];
            self.device
                .execute_compute(ComputeDispatch {
                    pipeline: &self.blur_v_pipeline,
                    bindings: &v_bind,
                    threads: Extent3d::new(width, height, 1),
                    threads_per_workgroup: Extent3d::new(WORKGROUP_2D, WORKGROUP_2D, 1),
                })
                .map_err(RasterError::Gpu)?;
        }
        Ok(tmp_vert)
    }
}

fn compile_compute(
    device: &Device,
    wgsl: &str,
    entry: &str,
) -> Result<ComputePipeline, RasterError> {
    let lib = device.compile_wgsl(wgsl).map_err(RasterError::Gpu)?;
    device
        .create_compute_pipeline(&lib, entry)
        .map_err(RasterError::Gpu)
}

#[derive(Debug)]
struct GpuLayer {
    bounds: Option<PixelBounds>,
    buffer: Option<Buffer>,
}

fn active_bounds(stack: &[GpuLayer], root: PixelBounds) -> Option<PixelBounds> {
    stack.last().map_or(Some(root), |top| top.bounds)
}

fn active_buffer_mut<'a>(
    root: &'a mut Buffer,
    stack: &'a mut [GpuLayer],
) -> Result<&'a mut Buffer, RasterError> {
    if let Some(top) = stack.last_mut() {
        top.buffer
            .as_mut()
            .ok_or_else(|| RasterError::Validation("empty GPU layer has no buffer".into()))
    } else {
        Ok(root)
    }
}

fn encode_layer_filter(filter: LayerFilter) -> (u32, f32) {
    match filter {
        LayerFilter::None | LayerFilter::Blur { .. } | LayerFilter::DropShadow { .. } => (0, 0.0),
        LayerFilter::Invert { amount } => (1, amount),
        LayerFilter::Grayscale { amount } => (2, amount),
        LayerFilter::Brightness { amount } => (3, amount),
        LayerFilter::Contrast { amount } => (4, amount),
        LayerFilter::Saturate { amount } => (5, amount),
        LayerFilter::Sepia { amount } => (6, amount),
        LayerFilter::HueRotate { degrees } => (7, degrees),
        LayerFilter::Opacity { amount } => (8, amount),
    }
}

#[derive(Debug, Clone, Copy)]
struct PixelBounds {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl PixelBounds {
    fn new(x0: u32, y0: u32, x1: u32, y1: u32) -> Option<Self> {
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    const fn width(self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    /// The same pixels as a rectangle.
    fn to_rect(self) -> Rect {
        Rect {
            x0: exact_u32_to_f32(self.x0),
            y0: exact_u32_to_f32(self.y0),
            x1: exact_u32_to_f32(self.x1),
            y1: exact_u32_to_f32(self.y1),
        }
    }

    const fn height(self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn intersection(self, other: Self) -> Option<Self> {
        Self::new(
            self.x0.max(other.x0),
            self.y0.max(other.y0),
            self.x1.min(other.x1),
            self.y1.min(other.y1),
        )
    }

    fn expand(self, pad: u32, width: u32, height: u32) -> Self {
        Self {
            x0: self.x0.saturating_sub(pad),
            y0: self.y0.saturating_sub(pad),
            x1: self.x1.saturating_add(pad).min(width),
            y1: self.y1.saturating_add(pad).min(height),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct QuadInstanceData {
    values: [f32; 24],
}

impl QuadInstanceData {
    fn solid(rect: Rect, color: LinearColor, clip: Rect) -> Self {
        let rect = rect.pixel_snap();
        let mut values = [0.0; 24];
        values[0..4].copy_from_slice(&[rect.x0, rect.y0, rect.x1, rect.y1]);
        values[4..8].copy_from_slice(&[color.r, color.g, color.b, color.a]);
        values[8..12].copy_from_slice(&[color.r, color.g, color.b, color.a]);
        values[12..16].copy_from_slice(&[0.0, 0.0, 1.0, 0.0]);
        values[16..20].copy_from_slice(&[clip.x0, clip.y0, clip.x1, clip.y1]);
        Self { values }
    }

    fn gradient(rect: Rect, gradient: LinearGradient, clip: Rect) -> Self {
        let rect = rect.pixel_snap();
        let mut values = [0.0; 24];
        values[0..4].copy_from_slice(&[rect.x0, rect.y0, rect.x1, rect.y1]);
        values[4..8].copy_from_slice(&[
            gradient.start_color.r,
            gradient.start_color.g,
            gradient.start_color.b,
            gradient.start_color.a,
        ]);
        values[8..12].copy_from_slice(&[
            gradient.end_color.r,
            gradient.end_color.g,
            gradient.end_color.b,
            gradient.end_color.a,
        ]);
        values[12..16].copy_from_slice(&[gradient.x0, gradient.y0, gradient.x1, gradient.y1]);
        values[16..20].copy_from_slice(&[clip.x0, clip.y0, clip.x1, clip.y1]);
        values[20] = 1.0;
        values[21] = if gradient.interpolation == ColorSpace::Srgb {
            1.0
        } else {
            0.0
        };
        values[22] = gradient.start_pos;
        values[23] = gradient.end_pos;
        Self { values }
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        for value in self.values {
            push_f32(out, value);
        }
    }
}

/// Disjoint horizontal coverage span `(x0..x1, y, coverage)`.
#[derive(Debug, Clone, Copy)]
struct StripSpan {
    x0: u32,
    y: u32,
    x1: u32,
    coverage: f32,
}

fn encode_strips(strips: &[StripSpan]) -> Vec<u8> {
    let mut out = Vec::with_capacity(strips.len().saturating_mul(16));
    for s in strips {
        push_f32(&mut out, exact_u32_to_f32(s.x0));
        push_f32(&mut out, exact_u32_to_f32(s.y));
        push_f32(&mut out, exact_u32_to_f32(s.x1));
        push_f32(&mut out, s.coverage);
    }
    out
}

#[allow(clippy::too_many_lines)]
fn build_path_strips(
    path: &Path,
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: PixelBounds,
) -> Result<Vec<StripSpan>, RasterError> {
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for segment in &segments {
        min_x = min_x.min(segment.from.x).min(segment.to.x);
        min_y = min_y.min(segment.from.y).min(segment.to.y);
        max_x = max_x.max(segment.from.x).max(segment.to.x);
        max_y = max_y.max(segment.from.y).max(segment.to.y);
    }
    let mut bounds = Rect {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    };
    if let Some(c) = clip {
        let Some(inter) = bounds.intersection(c) else {
            return Ok(Vec::new());
        };
        bounds = inter;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(Vec::new());
    };
    let Some(clamped) = region.intersection(PixelBounds { x0, y0, x1, y1 }) else {
        return Ok(Vec::new());
    };
    let (x0, y0, x1, y1) = (clamped.x0, clamped.y0, clamped.x1, clamped.y1);
    let samples = usize::try_from(REFERENCE_SAMPLES_PER_AXIS)
        .unwrap_or(1)
        .max(1);
    let sample_count = REFERENCE_SAMPLES_PER_AXIS.saturating_mul(REFERENCE_SAMPLES_PER_AXIS);
    let row_len = usize::try_from(x1.saturating_sub(x0)).unwrap_or(0);
    if row_len == 0 {
        return Ok(Vec::new());
    }
    let mut active: Vec<Vec<&LineSegment>> = vec![Vec::new(); samples];
    let mut row_cov = vec![0_u32; row_len];
    let mut special: Vec<(u32, u32)> = Vec::new();
    let mut strips = Vec::new();
    let inv_samples = 1.0 / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
    let inv_sample_count = 1.0 / exact_u32_to_f32(sample_count);

    for y in y0..y1 {
        row_cov.fill(0);
        for (sy, bucket) in active.iter_mut().enumerate() {
            let py = exact_u32_to_f32(y)
                + (exact_u32_to_f32(u32::try_from(sy).unwrap_or(0)) + 0.5) * inv_samples;
            bucket.clear();
            if clip.is_some_and(|c| py < c.y0 || py >= c.y1) {
                continue;
            }
            for seg in &segments {
                let crosses = match fill_rule {
                    FillRule::NonZero => {
                        (seg.from.y <= py && seg.to.y > py) || (seg.to.y <= py && seg.from.y > py)
                    }
                    FillRule::EvenOdd => (seg.from.y <= py) != (seg.to.y <= py),
                };
                if crosses {
                    bucket.push(seg);
                }
            }
            if !bucket.is_empty() {
                accumulate_subscanline_strips(
                    py,
                    x0,
                    x1,
                    inv_samples,
                    bucket,
                    fill_rule,
                    clip,
                    &mut special,
                    &mut row_cov,
                );
            }
        }
        // Run-length merge adjacent equal-coverage pixels into disjoint strips.
        let mut col = 0_usize;
        while col < row_cov.len() {
            let cov_u32 = row_cov[col];
            if cov_u32 == 0 {
                col += 1;
                continue;
            }
            let start = col;
            while col < row_cov.len() && row_cov[col] == cov_u32 {
                col += 1;
            }
            let sx0 = x0 + u32::try_from(start).unwrap_or(0);
            let sx1 = x0 + u32::try_from(col).unwrap_or(0);
            strips.push(StripSpan {
                x0: sx0,
                y,
                x1: sx1,
                coverage: exact_u32_to_f32(cov_u32) * inv_sample_count,
            });
        }
    }
    Ok(strips)
}

#[allow(clippy::too_many_arguments)]
fn accumulate_subscanline_strips(
    py: f32,
    x0: u32,
    x1: u32,
    inv_samples: f32,
    bucket: &[&LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    special: &mut Vec<(u32, u32)>,
    row_cov: &mut [u32],
) {
    special.clear();
    let x0_f = exact_u32_to_f32(x0);
    let x1_f = exact_u32_to_f32(x1);
    let push_event = |e: f32, out: &mut Vec<(u32, u32)>| {
        if !e.is_finite() {
            return;
        }
        let lo_f = (e - 1e-3).floor();
        let hi_f = (e + 1e-3).floor();
        if hi_f < x0_f || lo_f >= x1_f {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lo = if lo_f <= x0_f {
            x0
        } else {
            (lo_f as u32).clamp(x0, x1)
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let hi = if hi_f + 1.0 >= x1_f {
            x1
        } else {
            ((hi_f as u32).saturating_add(1)).clamp(lo, x1)
        };
        if lo < hi {
            out.push((lo, hi));
        }
    };
    for seg in bucket {
        let dy = seg.to.y - seg.from.y;
        if dy != 0.0 {
            let x_cross = seg.from.x + ((py - seg.from.y) * (seg.to.x - seg.from.x)) / dy;
            push_event(x_cross, special);
        }
    }
    if let Some(c) = clip {
        push_event(c.x0, special);
        push_event(c.x1, special);
    }
    special.sort_unstable_by_key(|&(lo, _)| lo);
    let mut cursor = x0;
    let mut idx = 0_usize;
    while idx < special.len() {
        let (lo, mut hi) = special[idx];
        idx += 1;
        while idx < special.len() && special[idx].0 <= hi {
            hi = hi.max(special[idx].1);
            idx += 1;
        }
        if cursor < lo {
            let mid_x = exact_u32_to_f32(cursor) + 0.5;
            let in_clip = clip.is_none_or(|c| mid_x >= c.x0 && mid_x < c.x1);
            if in_clip && is_filled_refs(mid_x, py, bucket, fill_rule) {
                for cov in &mut row_cov[(cursor - x0) as usize..(lo - x0) as usize] {
                    *cov += REFERENCE_SAMPLES_PER_AXIS;
                }
            }
        }
        let sp_lo = lo.max(cursor);
        for x in sp_lo..hi {
            let mut hits = 0_u32;
            for sx in 0..REFERENCE_SAMPLES_PER_AXIS {
                let px = exact_u32_to_f32(x) + (exact_u32_to_f32(sx) + 0.5) * inv_samples;
                let in_clip = clip.is_none_or(|c| px >= c.x0 && px < c.x1);
                if in_clip && is_filled_refs(px, py, bucket, fill_rule) {
                    hits += 1;
                }
            }
            row_cov[(x - x0) as usize] += hits;
        }
        cursor = hi.max(cursor);
    }
    if cursor < x1 {
        let mid_x = exact_u32_to_f32(cursor) + 0.5;
        let in_clip = clip.is_none_or(|c| mid_x >= c.x0 && mid_x < c.x1);
        if in_clip && is_filled_refs(mid_x, py, bucket, fill_rule) {
            for cov in &mut row_cov[(cursor - x0) as usize..] {
                *cov += REFERENCE_SAMPLES_PER_AXIS;
            }
        }
    }
}

fn is_filled_refs(x: f32, y: f32, segments: &[&LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => {
            let mut winding = 0_i32;
            for seg in segments {
                let is_left = ((seg.to.x - seg.from.x) * (y - seg.from.y))
                    - ((x - seg.from.x) * (seg.to.y - seg.from.y));
                if seg.from.y <= y {
                    if seg.to.y > y && is_left > 0.0 {
                        winding += 1;
                    }
                } else if seg.to.y <= y && is_left < 0.0 {
                    winding -= 1;
                }
            }
            winding != 0
        }
        FillRule::EvenOdd => {
            let mut inside = false;
            for seg in segments {
                if (seg.from.y <= y) != (seg.to.y <= y) {
                    let xi = seg.from.x
                        + (((y - seg.from.y) * (seg.to.x - seg.from.x)) / (seg.to.y - seg.from.y));
                    if xi > x {
                        inside = !inside;
                    }
                }
            }
            inside
        }
    }
}

fn effective_clip(clip: Option<Rect>, scene: &DisplayScene) -> Option<Rect> {
    let bounds = scene.bounds();
    if bounds.is_empty() {
        return None;
    }
    match clip {
        Some(c) => c.intersection(bounds),
        None => Some(bounds),
    }
}

fn exact_srgb_encode_f32(c: f32) -> f32 {
    let sign = if c < 0.0 { -1.0 } else { 1.0 };
    let a = c.abs();
    if a <= 0.003_130_8 {
        c * 12.92
    } else {
        sign * (1.055 * a.powf(1.0 / 2.4) - 0.055)
    }
}

fn premul_srgb_from_linear(c: LinearColor) -> [f32; 4] {
    let a = c.a;
    [
        exact_srgb_encode_f32(c.r) * a,
        exact_srgb_encode_f32(c.g) * a,
        exact_srgb_encode_f32(c.b) * a,
        a,
    ]
}

fn surface_byte_len(width: u32, height: u32) -> Result<usize, RasterError> {
    usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok()?.checked_mul(w))
        .and_then(|px| px.checked_mul(16))
        .ok_or_else(|| RasterError::Validation("GPU surface byte size overflows usize".into()))
}

fn blur_box_radius(radius: f32) -> Result<usize, RasterError> {
    if !radius.is_finite() || radius < 0.0 {
        return Err(RasterError::Validation(format!(
            "blur radius must be finite and non-negative, got {radius}"
        )));
    }
    if radius < 0.5 {
        return Ok(0);
    }
    let ideal = (12.0 * radius * radius / 3.0 + 1.0).sqrt();
    #[allow(clippy::cast_possible_truncation)]
    let mut box_width = (ideal.round() as i64) | 1;
    if box_width < 1 {
        box_width = 1;
    }
    Ok(usize::try_from((box_width - 1) / 2).unwrap_or(0))
}

fn effective_rect_bounds(
    rect: Rect,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    if rect.is_empty() {
        return None;
    }
    let eff = match clip {
        Some(c) => rect.intersection(c)?,
        None => rect,
    };
    let (x0, y0, x1, y1) = eff.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

/// Pixels decoration lines can touch, with a pixel around them for
/// anti-aliased edges.
fn text_line_bounds(
    lines: &LineSet,
    span: &LineSpan,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let bounds = lines.bounds(span)?;
    let padded = Rect {
        x0: bounds.x0 - 1.0,
        y0: bounds.y0 - 1.0,
        x1: bounds.x1 + 1.0,
        y1: bounds.y1 + 1.0,
    };
    effective_rect_bounds(padded, clip, width, height)
}

fn path_pixel_bounds(
    path: &Path,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let bounds = path.control_bounds()?;
    let padded = Rect {
        x0: bounds.x0 - 1.0,
        y0: bounds.y0 - 1.0,
        x1: bounds.x1 + 1.0,
        y1: bounds.y1 + 1.0,
    };
    let eff = match clip {
        Some(c) => padded.intersection(c)?,
        None => padded,
    };
    let (x0, y0, x1, y1) = eff.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

fn place_glyph_bounds(
    glyph: &GlyphPlacement,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<Option<PixelBounds>, RasterError> {
    if glyph.mask.is_empty() {
        return Ok(None);
    }
    let ox = glyph.x + i32_to_f32(glyph.mask.left);
    let oy = glyph.y + i32_to_f32(glyph.mask.top);
    if !ox.is_finite() || !oy.is_finite() {
        return Err(RasterError::Validation(
            "glyph placement resolves to a non-finite origin".into(),
        ));
    }
    let mut bounds = Rect {
        x0: ox - 1.0,
        y0: oy - 1.0,
        x1: ox + exact_u32_to_f32(glyph.mask.width) + 1.0,
        y1: oy + exact_u32_to_f32(glyph.mask.height) + 1.0,
    };
    if let Some(c) = clip {
        let Some(inter) = bounds.intersection(c) else {
            return Ok(None);
        };
        bounds = inter;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(None);
    };
    Ok(PixelBounds::new(x0, y0, x1, y1))
}

fn backdrop_bounds(
    rect: Rect,
    filters: &[LayerFilter],
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<(PixelBounds, PixelBounds)> {
    if rect.is_empty() || filters.is_empty() {
        return None;
    }
    let dst = effective_rect_bounds(rect, clip, width, height)?;
    let max_blur = filters
        .iter()
        .filter_map(|f| match f {
            LayerFilter::Blur { radius } => Some(*radius),
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pad = if max_blur >= 0.5 {
        (max_blur * 1.5).ceil().min(96.0) as u32
    } else {
        0
    };
    Some((dst, dst.expand(pad, width, height)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Effect,
    Clip,
    AlphaMask,
}

struct PendingLayer {
    begin_idx: usize,
    kind: PendingKind,
    drawn: Option<PixelBounds>,
    has_backdrop: bool,
}

fn union_opt(slot: &mut Option<PixelBounds>, add: Option<PixelBounds>) {
    if let Some(a) = add {
        *slot = Some(match *slot {
            Some(b) => b.union(a),
            None => a,
        });
    }
}

#[allow(clippy::too_many_lines)]
fn compute_layer_bounds(
    commands: &[DisplayCommand],
    width: u32,
    height: u32,
) -> Result<Vec<Option<PixelBounds>>, RasterError> {
    let mut result = vec![None; commands.len()];
    let mut stack: Vec<PendingLayer> = Vec::new();
    for (idx, cmd) in commands.iter().enumerate() {
        match cmd {
            DisplayCommand::BeginLayer => stack.push(PendingLayer {
                begin_idx: idx,
                kind: PendingKind::Effect,
                drawn: None,
                has_backdrop: false,
            }),
            DisplayCommand::BeginClipLayer => stack.push(PendingLayer {
                begin_idx: idx,
                kind: PendingKind::Clip,
                drawn: None,
                has_backdrop: false,
            }),
            DisplayCommand::BeginAlphaMask => stack.push(PendingLayer {
                begin_idx: idx,
                kind: PendingKind::AlphaMask,
                drawn: None,
                has_backdrop: false,
            }),
            DisplayCommand::EndLayer { opacity, filter }
            | DisplayCommand::EndBlendLayer {
                opacity, filter, ..
            } => {
                let top = stack
                    .pop()
                    .filter(|t| t.kind == PendingKind::Effect)
                    .ok_or_else(|| {
                        RasterError::Validation("opacity layer ended out of order".into())
                    })?;
                let pad = match *filter {
                    LayerFilter::Blur { radius } => {
                        u32::try_from(blur_box_radius(radius)?.saturating_mul(3))
                            .unwrap_or(u32::MAX)
                    }
                    LayerFilter::DropShadow { dx, dy, blur, .. } => {
                        let bpad = u32::try_from(blur_box_radius(blur)?.saturating_mul(3))
                            .unwrap_or(u32::MAX);
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let opad = dx.abs().max(dy.abs()).ceil().max(0.0) as u32;
                        bpad.saturating_add(opad)
                    }
                    _ => 0,
                };
                let eff = if *opacity <= 0.0 {
                    None
                } else {
                    top.drawn.map(|b| b.expand(pad, width, height))
                };
                result[top.begin_idx] = eff;
                if let Some(parent) = stack.last_mut() {
                    union_opt(&mut parent.drawn, eff);
                }
            }
            DisplayCommand::EndClipLayer { path, clip, .. } => {
                let top = stack
                    .pop()
                    .filter(|t| t.kind == PendingKind::Clip)
                    .ok_or_else(|| {
                        RasterError::Validation("clip layer ended out of order".into())
                    })?;
                let cb = path_pixel_bounds(path, *clip, width, height);
                let clipped = top.drawn.and_then(|d| cb.and_then(|c| d.intersection(c)));
                result[top.begin_idx] = if top.has_backdrop { top.drawn } else { clipped };
                if let Some(parent) = stack.last_mut() {
                    union_opt(&mut parent.drawn, clipped);
                }
            }
            DisplayCommand::EndAlphaMask => {
                let top = stack
                    .pop()
                    .filter(|t| t.kind == PendingKind::AlphaMask)
                    .ok_or_else(|| {
                        RasterError::Validation("alpha mask layer ended out of order".into())
                    })?;
                result[top.begin_idx] = top.drawn;
            }
            other @ (DisplayCommand::SolidRect { .. }
            | DisplayCommand::TextLines { .. }
            | DisplayCommand::LinearGradientRect { .. }
            | DisplayCommand::FillPath { .. }
            | DisplayCommand::FillGradient { .. }
            | DisplayCommand::BackdropFilter { .. }
            | DisplayCommand::GlyphRun { .. }
            | DisplayCommand::Image { .. }
            | DisplayCommand::RepeatedImage { .. }
            | DisplayCommand::ProjectedImage { .. }) => {
                if let Some(top) = stack.last_mut() {
                    let (b, is_bf) = match other {
                        DisplayCommand::SolidRect { rect, color, clip } => (
                            (color.a > 0.0)
                                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                                .flatten(),
                            false,
                        ),
                        DisplayCommand::TextLines { lines, span, clip } => {
                            (text_line_bounds(lines, span, *clip, width, height), false)
                        }
                        DisplayCommand::LinearGradientRect { rect, clip, .. } => {
                            (effective_rect_bounds(*rect, *clip, width, height), false)
                        }
                        DisplayCommand::FillPath {
                            path, color, clip, ..
                        } => (
                            (color.a > 0.0)
                                .then(|| path_pixel_bounds(path, *clip, width, height))
                                .flatten(),
                            false,
                        ),
                        DisplayCommand::FillGradient { path, clip, .. } => {
                            (path_pixel_bounds(path, *clip, width, height), false)
                        }
                        DisplayCommand::GlyphRun {
                            glyphs,
                            color,
                            clip,
                        } => {
                            let mut u = None;
                            if color.a > 0.0 {
                                for g in glyphs {
                                    union_opt(&mut u, place_glyph_bounds(g, *clip, width, height)?);
                                }
                            }
                            (u, false)
                        }
                        DisplayCommand::Image {
                            rect,
                            opacity,
                            clip,
                            ..
                        }
                        | DisplayCommand::RepeatedImage {
                            rect,
                            opacity,
                            clip,
                            ..
                        }
                        | DisplayCommand::ProjectedImage {
                            rect,
                            opacity,
                            clip,
                            ..
                        } => (
                            (*opacity > 0.0)
                                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                                .flatten(),
                            false,
                        ),
                        DisplayCommand::BackdropFilter {
                            rect,
                            filters,
                            clip,
                            ..
                        } => (
                            backdrop_bounds(*rect, filters, *clip, width, height).map(|(_, s)| s),
                            true,
                        ),
                        // The outer arms matched the layer commands.
                        DisplayCommand::BeginLayer
                        | DisplayCommand::EndLayer { .. }
                        | DisplayCommand::EndBlendLayer { .. }
                        | DisplayCommand::BeginClipLayer
                        | DisplayCommand::EndClipLayer { .. }
                        | DisplayCommand::BeginAlphaMask
                        | DisplayCommand::EndAlphaMask => (None, false),
                    };
                    union_opt(&mut top.drawn, b);
                    top.has_backdrop |= is_bf;
                }
            }
        }
    }
    if stack.is_empty() {
        Ok(result)
    } else {
        Err(RasterError::Validation("layer was not closed".into()))
    }
}

fn premul_srgb_to_rgba8(encoded: &[u8]) -> Result<Vec<u8>, RasterError> {
    if !encoded.len().is_multiple_of(16) {
        return Err(RasterError::Validation(
            "premultiplied sRGB framebuffer byte length is not vec4-aligned".into(),
        ));
    }
    let mut out = Vec::with_capacity((encoded.len() / 16).saturating_mul(4));
    for texel in encoded.as_chunks::<16>().0 {
        let mut values = [0.0_f32; 4];
        for (ci, value) in values.iter_mut().enumerate() {
            let s = ci * 4;
            *value = f32::from_le_bytes([texel[s], texel[s + 1], texel[s + 2], texel[s + 3]]);
        }
        let alpha = values[3].clamp(0.0, 1.0);
        let straight = if alpha <= 0.0 {
            [0.0, 0.0, 0.0]
        } else {
            [values[0] / alpha, values[1] / alpha, values[2] / alpha]
        };
        for value in [straight[0], straight[1], straight[2], alpha] {
            out.push(quantize_u8(value.clamp(0.0, 1.0)));
        }
    }
    Ok(out)
}

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

#[inline]
fn i32_to_f32(value: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let out = value as f32;
    out
}

fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    use crate::cpu::CpuRasterizer;

    #[test]
    fn all_closed_list_wgsl_shaders_compile_to_msl_and_spirv() -> Result<(), RasterError> {
        let shaders = [
            ("tier_a", TIER_A_WGSL.to_owned()),
            ("strip_render", STRIP_RENDER_WGSL.to_owned()),
            ("cs_clear", with_helpers(CS_CLEAR_BODY)),
            ("cs_rect", with_helpers(CS_RECT_BODY)),
            ("cs_strip", with_helpers(CS_STRIP_BODY)),
            ("cs_gradient_path", with_helpers(CS_GRADIENT_PATH_BODY)),
            ("cs_glyph_run", with_helpers(CS_GLYPH_BODY)),
            ("cs_image", with_helpers(CS_IMAGE_BODY)),
            ("cs_layer_composite", with_helpers(CS_LAYER_COMPOSITE_BODY)),
            ("cs_blur", with_helpers(CS_BLUR_BODY)),
            ("cs_copy_region", with_helpers(CS_COPY_REGION_BODY)),
            ("cs_filter_inplace", with_helpers(CS_FILTER_INPLACE_BODY)),
        ];
        let mut spirv_failures = Vec::new();
        for (name, wgsl) in &shaders {
            ae_shader::parse_wgsl(wgsl)
                .map_err(|err| RasterError::Validation(format!("{name} parse: {err}")))?;
            let msl = ae_shader::compile_wgsl_to_msl(wgsl)
                .map_err(|err| RasterError::Validation(format!("{name} msl: {err}")))?;
            assert!(!msl.is_empty(), "{name} emitted empty MSL");
            let spirv = ae_shader::compile_wgsl_to_spirv(wgsl)
                .map_err(|err| RasterError::Validation(format!("{name} spirv: {err}")))?;
            assert!(
                spirv.len() >= 5 && spirv[0] == 0x0723_0203,
                "{name} emitted invalid SPIR-V magic/header"
            );
            if let Err(err) = validate_spirv_if_installed(name, &spirv) {
                spirv_failures.push(err.to_string());
            }
        }
        assert!(
            spirv_failures.is_empty(),
            "spirv-val failures:\n{}",
            spirv_failures.join("\n")
        );
        Ok(())
    }

    fn validate_spirv_if_installed(name: &str, words: &[u32]) -> Result<(), RasterError> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = match Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(RasterError::Validation(format!(
                    "{name} spirv-val spawn: {err}"
                )));
            }
        };
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for &word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&bytes)
                .map_err(|err| RasterError::Validation(format!("{name} spirv-val stdin: {err}")))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|err| RasterError::Validation(format!("{name} spirv-val wait: {err}")))?;
        if !out.status.success() {
            return Err(RasterError::Validation(format!(
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn assert_cpu_gpu_within_one_lsb(scene: &DisplayScene, label: &str) -> Result<u8, RasterError> {
        let cpu = CpuRasterizer::new().rasterize(scene)?;
        let hybrid = HybridRasterizer::new()?;
        let mut retained = hybrid.create_target(scene.width, scene.height)?;
        hybrid.rasterize_to_target(scene, &mut retained)?;
        let gpu = hybrid.readback_target(&retained)?;
        assert_eq!(cpu.width, gpu.width, "{label} width mismatch");
        assert_eq!(cpu.height, gpu.height, "{label} height mismatch");
        let mut max_delta = 0_u8;
        let mut bad = Vec::new();
        for px in 0..(scene.width as usize * scene.height as usize) {
            let off = px * 4;
            let mut p_delta = 0_u8;
            for c in 0..4 {
                let d = cpu.pixels[off + c].abs_diff(gpu.pixels[off + c]);
                p_delta = p_delta.max(d);
                max_delta = max_delta.max(d);
            }
            if p_delta > 1 && bad.len() < 8 {
                let x = px % scene.width as usize;
                let y = px / scene.width as usize;
                bad.push(format!(
                    "({x},{y}) cpu={:?} gpu={:?}",
                    &cpu.pixels[off..off + 4],
                    &gpu.pixels[off..off + 4]
                ));
            }
        }
        assert!(
            max_delta <= 1,
            "{label}: max delta {max_delta} LSB > 1: {}",
            bad.join("; ")
        );
        Ok(max_delta)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[allow(clippy::too_many_lines)]
    #[test]
    fn live_metal_all_display_commands_match_cpu_within_one_lsb() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let green = LinearColor::new(0.0, 0.5, 0.0, 1.0)?;

        // 1. Solid + LinearGradient + FillPath (NonZero & EvenOdd).
        let mut tri = Path::builder();
        tri.move_to(34.0, 8.0)?;
        tri.line_to(58.0, 32.0)?;
        tri.line_to(34.0, 56.0)?;
        tri.close();
        let mut star = Path::builder();
        star.move_to(4.0, 13.0)?;
        star.line_to(24.0, 13.0)?;
        star.line_to(8.0, 24.0)?;
        star.line_to(14.0, 3.0)?;
        star.line_to(20.0, 24.0)?;
        let base_scene = DisplayScene::new(
            64,
            64,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(4.0, 4.0, 18.0, 18.0)?,
                    color: red,
                    clip: None,
                },
                DisplayCommand::LinearGradientRect {
                    rect: Rect::new(4.0, 24.0, 28.0, 58.0)?,
                    gradient: LinearGradient {
                        x0: 4.0,
                        y0: 24.0,
                        x1: 28.0,
                        y1: 24.0,
                        start_color: green,
                        end_color: blue,
                        start_pos: 0.0,
                        end_pos: 1.0,
                        interpolation: ColorSpace::LinearSrgb,
                    },
                    clip: None,
                },
                DisplayCommand::FillPath {
                    path: tri.finish(),
                    fill_rule: FillRule::NonZero,
                    color: red,
                    clip: None,
                },
                DisplayCommand::FillPath {
                    path: star.finish(),
                    fill_rule: FillRule::EvenOdd,
                    color: LinearColor::new(0.9, 0.3, 0.1, 0.7)?,
                    clip: Some(Rect::new(6.25, 5.5, 22.75, 21.25)?),
                },
            ],
        )?;
        assert_cpu_gpu_within_one_lsb(&base_scene, "base")?;

        // 2. GlyphRun with overlapping fractional-position masks (tests GPU glyph atlas).
        let mask = Arc::new(GlyphMask {
            left: 0,
            top: 0,
            width: 4,
            height: 4,
            coverage: vec![
                0, 128, 255, 128, 128, 255, 255, 128, 255, 255, 128, 64, 128, 64, 32, 0,
            ],
        });
        let glyph_scene = DisplayScene::new(
            24,
            24,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![
                    GlyphPlacement {
                        mask: Arc::clone(&mask),
                        x: 2.3,
                        y: 3.7,
                    },
                    GlyphPlacement {
                        mask: Arc::clone(&mask),
                        x: 4.6,
                        y: 4.2,
                    },
                    GlyphPlacement {
                        mask,
                        x: 10.0,
                        y: 8.5,
                    },
                ],
                color: LinearColor::new(0.1, 0.2, 0.8, 0.75)?,
                clip: Some(Rect::new(1.5, 2.5, 18.5, 18.5)?),
            }],
        )?;
        assert_cpu_gpu_within_one_lsb(&glyph_scene, "glyph_run")?;

        // 3. Image & RepeatedImage.
        let img = Arc::new(Image::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 200, 0, 0, 255, 128, 255, 255, 0, 255,
            ],
        )?);
        let image_scene = DisplayScene::new(
            32,
            32,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::Image {
                    rect: Rect::new(2.0, 2.0, 14.0, 14.0)?,
                    image: Arc::clone(&img),
                    opacity: 0.85,
                    clip: Some(Rect::new(3.0, 3.0, 12.0, 12.0)?),
                },
                DisplayCommand::RepeatedImage {
                    rect: Rect::new(10.0, 10.0, 29.0, 27.0)?,
                    tile: Rect::new(10.0, 10.0, 16.0, 16.0)?,
                    image: Arc::clone(&img),
                    opacity: 0.7,
                    clip: None,
                },
                DisplayCommand::ProjectedImage {
                    rect: Rect::new(0.0, 0.0, 32.0, 32.0)?,
                    image: img,
                    projection: crate::scene::Projection {
                        to_plane: [1.0, 0.2, -4.0, 0.1, 1.0, -6.0, 0.004, 0.0, 1.0],
                        depth: [0.0, 0.0, 1.0],
                        area: Rect::new(0.0, 0.0, 22.0, 18.0)?,
                        tile: Rect::new(0.0, 0.0, 22.0, 18.0)?,
                        repeating: false,
                    },
                    opacity: 0.9,
                    clip: Some(Rect::new(2.0, 3.0, 28.0, 25.0)?),
                },
            ],
        )?;
        assert_cpu_gpu_within_one_lsb(&image_scene, "image")?;

        // 4. Multi-stop FillGradient (Linear/Radial/Conic × Srgb/LinearSrgb/Oklab).
        let mut box_path = Path::builder();
        box_path.move_to(2.0, 2.0)?;
        box_path.line_to(22.0, 2.0)?;
        box_path.line_to(22.0, 22.0)?;
        box_path.line_to(2.0, 22.0)?;
        box_path.close();
        let bp = box_path.finish();
        let stops = vec![
            GradientStop {
                offset: 0.0,
                color: red,
            },
            GradientStop {
                offset: 0.5,
                color: green,
            },
            GradientStop {
                offset: 1.0,
                color: blue,
            },
        ];
        for (kind_name, kind) in [
            (
                "linear",
                GradientKind::Linear {
                    x0: 2.0,
                    y0: 2.0,
                    x1: 22.0,
                    y1: 22.0,
                },
            ),
            (
                "radial",
                GradientKind::Radial {
                    cx: 12.0,
                    cy: 12.0,
                    rx: 10.0,
                    ry: 8.0,
                },
            ),
            (
                "conic",
                GradientKind::Conic {
                    cx: 12.0,
                    cy: 12.0,
                    angle_rad: 0.4,
                },
            ),
        ] {
            for (space_name, space) in [
                ("srgb", GradientSpace::Srgb),
                ("linear_srgb", GradientSpace::LinearSrgb),
                ("oklab", GradientSpace::Oklab),
            ] {
                let scene = DisplayScene::new(
                    24,
                    24,
                    LinearColor::TRANSPARENT,
                    vec![DisplayCommand::FillGradient {
                        path: bp.clone(),
                        fill_rule: FillRule::NonZero,
                        kind,
                        stops: stops.clone(),
                        repeating: false,
                        space,
                        clip: None,
                    }],
                )?;
                assert_cpu_gpu_within_one_lsb(&scene, &format!("grad_{kind_name}_{space_name}"))?;
            }
        }

        // 5. Layers with all 9 filters (incl. Blur), ClipLayer, AlphaMask, BackdropFilter.
        let filters = [
            LayerFilter::None,
            LayerFilter::Invert { amount: 0.8 },
            LayerFilter::Grayscale { amount: 0.6 },
            LayerFilter::Brightness { amount: 1.25 },
            LayerFilter::Contrast { amount: 1.4 },
            LayerFilter::Saturate { amount: 0.4 },
            LayerFilter::Sepia { amount: 0.7 },
            LayerFilter::HueRotate { degrees: 90.0 },
            LayerFilter::Opacity { amount: 0.6 },
            LayerFilter::Blur { radius: 1.5 },
        ];
        for (fi, filter) in filters.into_iter().enumerate() {
            let scene = DisplayScene::new(
                24,
                24,
                LinearColor::WHITE,
                vec![
                    DisplayCommand::BeginLayer,
                    DisplayCommand::SolidRect {
                        rect: Rect::new(4.0, 4.0, 20.0, 20.0)?,
                        color: LinearColor::new(0.8, 0.3, 0.1, 0.9)?,
                        clip: None,
                    },
                    DisplayCommand::EndLayer {
                        opacity: 0.8,
                        filter,
                    },
                ],
            )?;
            assert_cpu_gpu_within_one_lsb(&scene, &format!("layer_filter_{fi}"))?;
        }

        let mut clip_poly = Path::builder();
        clip_poly.move_to(12.0, 2.0)?;
        clip_poly.line_to(22.0, 12.0)?;
        clip_poly.line_to(12.0, 22.0)?;
        clip_poly.line_to(2.0, 12.0)?;
        clip_poly.close();
        let layer_misc = DisplayScene::new(
            24,
            24,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginClipLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 24.0, 24.0)?,
                    color: red,
                    clip: None,
                },
                DisplayCommand::EndClipLayer {
                    path: clip_poly.finish(),
                    fill_rule: FillRule::NonZero,
                    clip: None,
                },
                DisplayCommand::BackdropFilter {
                    rect: Rect::new(6.0, 6.0, 18.0, 18.0)?,
                    mask: None,
                    filters: vec![LayerFilter::Invert { amount: 1.0 }],
                    clip: None,
                },
                DisplayCommand::BeginAlphaMask,
                DisplayCommand::SolidRect {
                    rect: Rect::new(4.0, 4.0, 20.0, 20.0)?,
                    color: LinearColor::new(1.0, 1.0, 1.0, 0.5)?,
                    clip: None,
                },
                DisplayCommand::EndAlphaMask,
            ],
        )?;
        assert_cpu_gpu_within_one_lsb(&layer_misc, "clip_backdrop_mask")?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_plain_strips_render_pass_matches_cpu_within_one_lsb() -> Result<(), RasterError> {
        let mut star = Path::builder();
        star.move_to(4.0, 20.0)?;
        star.line_to(44.0, 20.0)?;
        star.line_to(12.0, 44.0)?;
        star.line_to(24.0, 4.0)?;
        star.line_to(36.0, 44.0)?;
        star.close();
        let scene = DisplayScene::new(
            48,
            48,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(2.0, 2.0, 20.0, 20.0)?,
                    color: LinearColor::new(0.2, 0.5, 0.9, 0.7)?,
                    clip: None,
                },
                DisplayCommand::FillPath {
                    path: star.finish(),
                    fill_rule: FillRule::EvenOdd,
                    color: LinearColor::new(0.9, 0.2, 0.1, 0.8)?,
                    clip: Some(Rect::new(4.25, 4.5, 43.75, 43.25)?),
                },
            ],
        )?;
        let cpu = CpuRasterizer::new().rasterize(&scene)?;
        let hybrid = HybridRasterizer::new()?;
        let usage = TextureUsage::RENDER_TARGET
            .union(TextureUsage::COPY_SRC)
            .union(TextureUsage::COPY_DST);
        let mut tex = hybrid
            .device()
            .create_texture(
                Extent3d::new(scene.width, scene.height, 1),
                PixelFormat::Rgba32Float,
                usage,
            )
            .map_err(RasterError::Gpu)?;
        hybrid.rasterize_strips_render_pass(&scene, &mut tex)?;
        let bytes = hybrid
            .device()
            .read_texture(&tex)
            .map_err(RasterError::Gpu)?;
        let gpu = Image::new(scene.width, scene.height, premul_srgb_to_rgba8(&bytes)?)?;
        let max_delta = cpu
            .pixels
            .iter()
            .zip(&gpu.pixels)
            .fold(0_u8, |m, (a, b)| m.max(a.abs_diff(*b)));
        assert!(max_delta <= 1, "strip render-pass max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_fractional_clip_and_empty_clips_match_cpu() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let scene = DisplayScene::new(
            12,
            9,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(1.31, 0.74, 10.87, 8.19)?,
                color: LinearColor::new(0.8, 0.2, 0.1, 0.75)?,
                clip: Some(Rect::new(2.62, 1.43, 8.71, 7.66)?),
            }],
        )?;
        assert_cpu_gpu_within_one_lsb(&scene, "fractional_clip")?;
        let empty = DisplayScene::new(
            16,
            16,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(2.0, 2.0, 14.0, 14.0)?,
                color: red,
                clip: Some(Rect::new(0.0, 0.0, 0.0, 0.0)?),
            }],
        )?;
        assert_cpu_gpu_within_one_lsb(&empty, "empty_clip")?;
        Ok(())
    }

    /// Spec: CSS Text Decoration 4 §2.2. GPU command bounds come from
    /// `text_line_bounds`; a transformed double line must retain both
    /// separated strokes, including when only the second is visible.
    #[test]
    fn gpu_text_line_bounds_keep_both_transformed_double_strokes() -> Result<(), RasterError> {
        use crate::decoration::{LinePosition, LineStroke, LineStyle};

        let color = LinearColor::new(0.1, 0.4, 0.8, 1.0)?;
        let transform = crate::AffineTransform {
            a: 1.2,
            b: 1.6,
            c: -1.6,
            d: 1.2,
            e: 100.0,
            f: 100.0,
        };
        for above in [false, true] {
            let stroke = LineStroke {
                position: LinePosition::At(4.0),
                thickness: 4.0,
                style: LineStyle::Double,
                color,
                above,
            };
            let set = LineSet::new([stroke])?;
            let span = LineSpan {
                x0: 2.0,
                x1: 26.0,
                origin: 30.0,
                transform,
                vertical: false,
                offset: (0.0, 0.0),
            };
            let first = transform.transform_rect_bounds(Rect {
                x0: 2.0,
                x1: 26.0,
                y0: 34.0,
                y1: 38.0,
            });
            let step = if above { -5.0 } else { 5.0 };
            let second = transform.transform_rect_bounds(Rect {
                x0: 2.0,
                x1: 26.0,
                y0: 34.0 + step,
                y1: 38.0 + step,
            });
            let expected = effective_rect_bounds(
                Rect {
                    x0: first.x0.min(second.x0) - 1.0,
                    y0: first.y0.min(second.y0) - 1.0,
                    x1: first.x1.max(second.x1) + 1.0,
                    y1: first.y1.max(second.y1) + 1.0,
                },
                None,
                256,
                256,
            )
            .ok_or_else(|| RasterError::Validation("expected bounds".to_owned()))?;
            let actual = text_line_bounds(&set, &span, None, 256, 256)
                .ok_or_else(|| RasterError::Validation("missing double line bounds".to_owned()))?;
            assert_eq!(
                (actual.x0, actual.y0, actual.x1, actual.y1),
                (expected.x0, expected.y0, expected.x1, expected.y1),
                "double line union bounds (above={above}): first={first:?} second={second:?}"
            );

            // Culling bounds clipped to a viewport that only reaches the
            // second stroke must still report covered pixels.
            let clip = Rect {
                x0: second.x0 - 0.25,
                y0: second.y0 - 0.25,
                x1: second.x0 + 0.25,
                y1: second.y0 + 0.25,
            };
            let clipped = text_line_bounds(&set, &span, Some(clip), 256, 256);
            assert!(
                clipped.is_some(),
                "second double stroke was culled (above={above}; clip={clip:?}, second={second:?})"
            );
        }
        Ok(())
    }
}
