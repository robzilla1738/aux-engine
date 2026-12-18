//! Exact deterministic CPU reference rasterizer.
//!
//! This implementation uses ordered IEEE-754 binary32 arithmetic and never calls
//! `mul_add`/FMA. It is the canonical golden oracle for all GPU backends.
//!
//! Spec: Aux Engine SPEC §13 (Exact Deterministic CPU Rasterizer);
//! SVG 2 §9.4.3 (fill rules); Compositing and Blending 1 §5.1 (`source-over`).

use crate::RasterError;
use crate::color::{
    ColorSpace, LinearColor, PremulLinearColor, quantize_u8, srgb_decode, srgb_encode,
};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment, Path};
use crate::scene::{DisplayCommand, DisplayScene, GlyphPlacement, Image};

/// Anti-aliasing sample count per axis used by the canonical rasterizer.
pub const REFERENCE_SAMPLES_PER_AXIS: u32 = 8;
/// Flattening tolerance shared by CPU and hybrid GPU rasterization.
pub const REFERENCE_FLATTEN_TOLERANCE: f32 = 0.0625;

/// Deterministic CPU reference rasterizer.
#[derive(Debug, Default, Clone, Copy)]
pub struct CpuRasterizer;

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

struct LayerSurface {
    ox: u32,
    oy: u32,
    width: u32,
    height: u32,
    pixels: Vec<PremulLinearColor>,
}

impl LayerSurface {
    fn empty() -> Self {
        Self {
            ox: 0,
            oy: 0,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }

    fn new(bounds: Option<PixelBounds>, fill: PremulLinearColor) -> Result<Self, RasterError> {
        let Some(bounds) = bounds else {
            return Ok(Self::empty());
        };
        let width = bounds.x1 - bounds.x0;
        let height = bounds.y1 - bounds.y0;
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok()?.checked_mul(w))
            .ok_or_else(|| RasterError::Validation("layer pixel count overflows usize".into()))?;
        Ok(Self {
            ox: bounds.x0,
            oy: bounds.y0,
            width,
            height,
            pixels: vec![fill; pixel_count],
        })
    }

    fn bounds(&self) -> Option<PixelBounds> {
        PixelBounds::new(
            self.ox,
            self.oy,
            self.ox.saturating_add(self.width),
            self.oy.saturating_add(self.height),
        )
    }

    fn clamp_region(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> Option<(u32, u32, u32, u32)> {
        let bounds = self
            .bounds()?
            .intersection(PixelBounds { x0, y0, x1, y1 })?;
        Some((bounds.x0, bounds.y0, bounds.x1, bounds.y1))
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        let lx = x.checked_sub(self.ox)?;
        let ly = y.checked_sub(self.oy)?;
        if lx >= self.width || ly >= self.height {
            return None;
        }
        Some((ly as usize) * (self.width as usize) + (lx as usize))
    }

    fn pixel(&self, x: u32, y: u32) -> Option<PremulLinearColor> {
        let idx = self.index(x, y)?;
        self.pixels.get(idx).copied()
    }

    fn set_pixel(&mut self, x: u32, y: u32, color: PremulLinearColor) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = color;
        }
    }

    fn blend_pixel(&mut self, x: u32, y: u32, color: PremulLinearColor) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = composite_srgb(color, self.pixels[idx]);
        }
    }

    #[inline]
    fn blend_pixel_with(
        &mut self,
        x: u32,
        y: u32,
        color: PremulLinearColor,
        blender: &mut SrgbBlender,
    ) {
        if let Some(idx) = self.index(x, y) {
            self.pixels[idx] = blender.blend(color, self.pixels[idx]);
        }
    }
}

fn union_bounds(slot: &mut Option<PixelBounds>, add: Option<PixelBounds>) {
    if let Some(add) = add {
        *slot = Some(match *slot {
            Some(existing) => existing.union(add),
            None => add,
        });
    }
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
    let effective = if let Some(clip) = clip {
        rect.intersection(clip)?
    } else {
        rect
    };
    let (x0, y0, x1, y1) = effective.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

fn path_pixel_bounds(
    path: &Path,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    let bounds = path.control_bounds()?;
    // Guard against 1-ULP De Casteljau subdivision rounding at bounds edges.
    let padded = Rect {
        x0: bounds.x0 - 1.0,
        y0: bounds.y0 - 1.0,
        x1: bounds.x1 + 1.0,
        y1: bounds.y1 + 1.0,
    };
    let effective = if let Some(clip) = clip {
        padded.intersection(clip)?
    } else {
        padded
    };
    let (x0, y0, x1, y1) = effective.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

fn backdrop_bounds(
    rect: Rect,
    filters: &[crate::scene::LayerFilter],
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
            crate::scene::LayerFilter::Blur { radius } => Some(*radius),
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

fn command_pixel_bounds(
    command: &DisplayCommand,
    width: u32,
    height: u32,
) -> Result<(Option<PixelBounds>, bool), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, color, clip } => {
            let bounds = (color.a > 0.0)
                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::LinearGradientRect { rect, clip, .. } => {
            Ok((effective_rect_bounds(*rect, *clip, width, height), false))
        }
        DisplayCommand::FillPath {
            path, color, clip, ..
        } => {
            let bounds = (color.a > 0.0)
                .then(|| path_pixel_bounds(path, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::FillGradient { path, clip, .. } => {
            Ok((path_pixel_bounds(path, *clip, width, height), false))
        }
        DisplayCommand::GlyphRun {
            glyphs,
            color,
            clip,
        } => {
            if color.a <= 0.0 {
                return Ok((None, false));
            }
            let mut placed = Vec::new();
            for glyph in glyphs {
                if let Some(span) = place_glyph(glyph, *clip, width, height)? {
                    placed.push(span);
                }
            }
            let bounds =
                union_span(&placed).and_then(|(x0, y0, x1, y1)| PixelBounds::new(x0, y0, x1, y1));
            Ok((bounds, false))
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
        } => {
            let bounds = (*opacity > 0.0)
                .then(|| effective_rect_bounds(*rect, *clip, width, height))
                .flatten();
            Ok((bounds, false))
        }
        DisplayCommand::BackdropFilter {
            rect,
            filters,
            clip,
            ..
        } => {
            let read_bounds =
                backdrop_bounds(*rect, filters, *clip, width, height).map(|(_, src)| src);
            Ok((read_bounds, true))
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => Ok((None, false)),
    }
}

/// Computes the minimal document-space pixel bounds for each offscreen layer
/// so offscreen allocation and box blurs scale with each layer's content
/// rather than the full viewport canvas.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingLayerKind {
    Effect,
    Clip,
    AlphaMask,
}

struct PendingLayer {
    begin_idx: usize,
    kind: PendingLayerKind,
    drawn: Option<PixelBounds>,
    has_backdrop: bool,
}

fn push_pending_layer(stack: &mut Vec<PendingLayer>, begin_idx: usize, kind: PendingLayerKind) {
    stack.push(PendingLayer {
        begin_idx,
        kind,
        drawn: None,
        has_backdrop: false,
    });
}

fn pop_pending_layer(
    stack: &mut Vec<PendingLayer>,
    expected: PendingLayerKind,
    label: &str,
) -> Result<PendingLayer, RasterError> {
    let Some(top) = stack.pop() else {
        return Err(RasterError::Validation(format!(
            "{label} layer ended before it began"
        )));
    };
    if top.kind != expected {
        return Err(RasterError::Validation(format!(
            "{label} layer ended a mismatched layer"
        )));
    }
    Ok(top)
}

fn compute_layer_bounds(
    commands: &[DisplayCommand],
    width: u32,
    height: u32,
) -> Result<Vec<Option<PixelBounds>>, RasterError> {
    let mut result = vec![None; commands.len()];
    let mut stack: Vec<PendingLayer> = Vec::new();
    for (idx, command) in commands.iter().enumerate() {
        match command {
            DisplayCommand::BeginLayer => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::Effect);
            }
            DisplayCommand::BeginClipLayer => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::Clip);
            }
            DisplayCommand::BeginAlphaMask => {
                push_pending_layer(&mut stack, idx, PendingLayerKind::AlphaMask);
            }
            DisplayCommand::EndLayer { opacity, filter } => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::Effect, "opacity")?;
                let pad = match *filter {
                    crate::scene::LayerFilter::Blur { radius } => {
                        let box_radius = blur_box_radius(radius)?;
                        u32::try_from(box_radius.saturating_mul(3)).unwrap_or(u32::MAX)
                    }
                    _ => 0,
                };
                let effective = if *opacity <= 0.0 {
                    None
                } else {
                    top.drawn.map(|b| b.expand(pad, width, height))
                };
                result[top.begin_idx] = effective;
                if let Some(parent) = stack.last_mut() {
                    union_bounds(&mut parent.drawn, effective);
                }
            }
            DisplayCommand::EndClipLayer { path, clip, .. } => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::Clip, "clip")?;
                let clip_bounds = path_pixel_bounds(path, *clip, width, height);
                let clipped = top
                    .drawn
                    .and_then(|d| clip_bounds.and_then(|c| d.intersection(c)));
                result[top.begin_idx] = if top.has_backdrop { top.drawn } else { clipped };
                if let Some(parent) = stack.last_mut() {
                    union_bounds(&mut parent.drawn, clipped);
                }
            }
            DisplayCommand::EndAlphaMask => {
                let top = pop_pending_layer(&mut stack, PendingLayerKind::AlphaMask, "alpha mask")?;
                result[top.begin_idx] = top.drawn;
            }
            drawn_cmd => {
                if let Some(top) = stack.last_mut() {
                    let (bounds, is_backdrop) = command_pixel_bounds(drawn_cmd, width, height)?;
                    union_bounds(&mut top.drawn, bounds);
                    top.has_backdrop |= is_backdrop;
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(RasterError::Validation(
            "opacity layer was not closed".into(),
        ));
    }
    Ok(result)
}

/// Pre-rasterized sRGB sprite or clean background surface used by compositor
/// animation fast paths to blend cached layers over static backgrounds in
/// `O(dirty_pixels)` without re-rasterizing geometry, shadows, or glyphs.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over` in sRGB);
/// CSS Transforms 1 §5; CSS Color 4 §4.4.
#[derive(Debug, Clone)]
pub struct SrgbSpriteSurface {
    /// Surface width in device pixels.
    pub width: u32,
    /// Surface height in device pixels.
    pub height: u32,
    /// Straight-alpha gamma-encoded sRGB pixels `[r, g, b, a]` in `[0, 1]`
    /// encoded with the rasterizer's exact sRGB transfer curve.
    pub srgb: Vec<[f32; 4]>,
    /// Exact 8-bit sRGB RGBA quantization of the same surface for bit-exact
    /// fast copies of transparent background regions and opaque integer pixels.
    pub rgba: Vec<u8>,
}

impl SrgbSpriteSurface {
    /// Approximate heap bytes retained by this surface.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        self.srgb
            .len()
            .saturating_mul(std::mem::size_of::<[f32; 4]>())
            .saturating_add(self.rgba.len())
    }

    /// Extracts a cropped sub-rectangle `(x..x+width, y..y+height)`.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if the crop exceeds the surface bounds.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<Self, RasterError> {
        let end_x = x
            .checked_add(width)
            .ok_or_else(|| RasterError::Validation("sprite crop x overflows u32".into()))?;
        let end_y = y
            .checked_add(height)
            .ok_or_else(|| RasterError::Validation("sprite crop y overflows u32".into()))?;
        if end_x > self.width || end_y > self.height {
            return Err(RasterError::Validation(
                "sprite crop exceeds surface dimensions".into(),
            ));
        }
        let out_w = width as usize;
        let out_h = height as usize;
        let src_w = self.width as usize;
        let crop_x = x as usize;
        let crop_y = y as usize;
        let mut srgb = vec![[0.0_f32; 4]; out_w.saturating_mul(out_h)];
        let mut rgba = vec![0_u8; out_w.saturating_mul(out_h).saturating_mul(4)];
        for row in 0..out_h {
            let src_px_off = (crop_y + row) * src_w + crop_x;
            let dst_px_off = row * out_w;
            srgb[dst_px_off..dst_px_off + out_w]
                .copy_from_slice(&self.srgb[src_px_off..src_px_off + out_w]);
            let src_b = src_px_off * 4;
            let dst_b = dst_px_off * 4;
            rgba[dst_b..dst_b + out_w * 4].copy_from_slice(&self.rgba[src_b..src_b + out_w * 4]);
        }
        Ok(Self {
            width,
            height,
            srgb,
            rgba,
        })
    }
}

impl CpuRasterizer {
    /// Creates a reference rasterizer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Rasterizes a complete display scene with deterministic ordered arithmetic.
    ///
    /// # Errors
    /// Returns validation errors for malformed scene geometry or memory-size overflow.
    pub fn rasterize(&self, scene: &DisplayScene) -> Result<Image, RasterError> {
        let framebuffer = rasterize_to_surface(scene)?;
        let pixels = quantize_surface_rgba8(&framebuffer);
        Image::new(scene.width, scene.height, pixels)
    }

    /// Rasterizes a display scene into an [`SrgbSpriteSurface`] retaining both
    /// unquantized straight-alpha sRGB floats (for exact source-over blending)
    /// and quantized RGBA8 bytes.
    ///
    /// # Errors
    /// Returns validation errors for malformed scene geometry or memory-size overflow.
    pub fn rasterize_sprite_surface(
        &self,
        scene: &DisplayScene,
    ) -> Result<SrgbSpriteSurface, RasterError> {
        let framebuffer = rasterize_to_surface(scene)?;
        let rgba = quantize_surface_rgba8(&framebuffer);
        let enc_lut = crate::color::srgb_encode_sqrt_lut();
        let mut srgb = Vec::with_capacity(framebuffer.pixels.len());
        for color in framebuffer.pixels {
            if color.a <= 0.0 {
                srgb.push([0.0, 0.0, 0.0, 0.0]);
            } else {
                let a = color.a.clamp(0.0, 1.0);
                let inv_a = 1.0 / a;
                srgb.push([
                    crate::color::srgb_encode_with_lut(color.r * inv_a, enc_lut),
                    crate::color::srgb_encode_with_lut(color.g * inv_a, enc_lut),
                    crate::color::srgb_encode_with_lut(color.b * inv_a, enc_lut),
                    a,
                ]);
            }
        }
        Ok(SrgbSpriteSurface {
            width: scene.width,
            height: scene.height,
            srgb,
            rgba,
        })
    }
}

fn rasterize_to_surface(scene: &DisplayScene) -> Result<LayerSurface, RasterError> {
    scene.validate()?;
    let width = usize::try_from(scene.width)
        .map_err(|_| RasterError::Validation("scene width does not fit usize".into()))?;
    let height = usize::try_from(scene.height)
        .map_err(|_| RasterError::Validation("scene height does not fit usize".into()))?;
    let _pixel_count = width
        .checked_mul(height)
        .ok_or_else(|| RasterError::Validation("scene pixel count overflows usize".into()))?;
    let layer_bounds = compute_layer_bounds(&scene.commands, scene.width, scene.height)?;
    let root_bounds = PixelBounds::new(0, 0, scene.width, scene.height);
    let mut stack = vec![LayerSurface::new(
        root_bounds,
        PremulLinearColor::from_straight(scene.background),
    )?];

    let mut blender = SrgbBlender::new();
    for (idx, command) in scene.commands.iter().enumerate() {
        match command {
            DisplayCommand::BeginLayer
            | DisplayCommand::BeginClipLayer
            | DisplayCommand::BeginAlphaMask => {
                stack.push(LayerSurface::new(
                    layer_bounds[idx],
                    PremulLinearColor::from_straight(LinearColor::TRANSPARENT),
                )?);
            }
            DisplayCommand::EndLayer { opacity, filter } => {
                composite_top_layer(&mut stack, *opacity, *filter, &mut blender)?;
            }
            DisplayCommand::EndClipLayer {
                path,
                fill_rule,
                clip,
            } => {
                composite_clip_layer(
                    &mut stack,
                    path,
                    *fill_rule,
                    *clip,
                    scene.width,
                    scene.height,
                )?;
            }
            DisplayCommand::EndAlphaMask => {
                composite_alpha_mask(&mut stack)?;
            }
            drawn => {
                let frame = current_frame(&mut stack)?;
                draw_command(frame, scene.width, scene.height, drawn, &mut blender)?;
            }
        }
    }
    if stack.len() != 1 {
        return Err(RasterError::Validation(
            "opacity layer was not closed".into(),
        ));
    }
    stack
        .pop()
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))
}

fn quantize_surface_rgba8(framebuffer: &LayerSurface) -> Vec<u8> {
    let tables = crate::color::srgb_quantize_tables();
    let mut pixels = vec![0_u8; framebuffer.pixels.len().saturating_mul(4)];
    let mut q_cache: [([u32; 4], [u8; 4], bool); 256] = [([0; 4], [0; 4], false); 256];
    let mut last_bits: Option<[u32; 4]> = None;
    let mut last_rgba = [0_u8; 4];
    for (&color, dst) in framebuffer.pixels.iter().zip(pixels.as_chunks_mut::<4>().0) {
        let bits = [
            color.r.to_bits(),
            color.g.to_bits(),
            color.b.to_bits(),
            color.a.to_bits(),
        ];
        let rgba = if last_bits == Some(bits) {
            last_rgba
        } else {
            let slot = hash_color_bits(bits);
            let entry = &mut q_cache[slot];
            let encoded = if entry.2 && entry.0 == bits {
                entry.1
            } else {
                let e = color.to_rgba8_srgb_with_tables(tables);
                *entry = (bits, e, true);
                e
            };
            last_bits = Some(bits);
            last_rgba = encoded;
            encoded
        };
        *dst = rgba;
    }
    pixels
}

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
fn srgb_roundtrip_thresholds() -> &'static [f32; 255] {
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
fn quantize_srgb_roundtrip(v: f32, thresholds: &[f32; 255]) -> u8 {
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
fn composite_sprite_bilinear(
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

fn restore_bg_and_fg_rect(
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

fn current_frame(stack: &mut [LayerSurface]) -> Result<&mut LayerSurface, RasterError> {
    stack
        .last_mut()
        .ok_or_else(|| RasterError::Validation("raster framebuffer is missing".into()))
}

fn composite_clip_layer(
    stack: &mut Vec<LayerSurface>,
    path: &crate::path::Path,
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    }
    let Some(layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "clip layer ended before it began".into(),
        ));
    };
    let Some(region) = layer
        .bounds()
        .and_then(|lb| lb.intersection(parent.bounds()?))
    else {
        return Ok(());
    };
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        Some(region),
        |x, y, coverage| {
            let src = layer.pixel(x, y).unwrap_or_else(transparent);
            if src.a > 0.0 {
                parent.blend_pixel(x, y, src.scaled_coverage(coverage));
            }
            Ok(())
        },
    )
}

fn composite_alpha_mask(stack: &mut Vec<LayerSurface>) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    }
    let Some(mask) = stack.pop() else {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    };
    let Some(target) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "alpha mask layer ended before it began".into(),
        ));
    };
    let Some(tb) = target.bounds() else {
        return Ok(());
    };
    for y in tb.y0..tb.y1 {
        for x in tb.x0..tb.x1 {
            let ma = mask.pixel(x, y).map_or(0.0, |p| p.a.clamp(0.0, 1.0));
            if let Some(src) = target.pixel(x, y) {
                target.set_pixel(
                    x,
                    y,
                    PremulLinearColor {
                        r: src.r * ma,
                        g: src.g * ma,
                        b: src.b * ma,
                        a: src.a * ma,
                    },
                );
            }
        }
    }
    Ok(())
}

fn composite_top_layer(
    stack: &mut Vec<LayerSurface>,
    opacity: f32,
    filter: crate::scene::LayerFilter,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    if stack.len() < 2 {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    }
    let Some(mut layer) = stack.pop() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    let Some(parent) = stack.last_mut() else {
        return Err(RasterError::Validation(
            "opacity layer ended before it began".into(),
        ));
    };
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some(region) = layer
        .bounds()
        .and_then(|lb| lb.intersection(parent.bounds()?))
    else {
        return Ok(());
    };
    // A blur reads the whole composited layer, so it runs once over the layer
    // buffer before the per-pixel composite (Filter Effects 1 §8.3).
    let per_pixel_filter = match filter {
        crate::scene::LayerFilter::Blur { radius } => {
            blur_layer(&mut layer.pixels, layer.width, layer.height, radius)?;
            crate::scene::LayerFilter::None
        }
        other => other,
    };
    let region_w = (region.x1 - region.x0) as usize;
    let src_stride = layer.width as usize;
    let dst_stride = parent.width as usize;
    let src_x_off = (region.x0 - layer.ox) as usize;
    let dst_x_off = (region.x0 - parent.ox) as usize;
    let no_filter = per_pixel_filter == crate::scene::LayerFilter::None;
    for y in region.y0..region.y1 {
        let src_start = ((y - layer.oy) as usize) * src_stride + src_x_off;
        let dst_start = ((y - parent.oy) as usize) * dst_stride + dst_x_off;
        let src_row = &layer.pixels[src_start..src_start + region_w];
        let dst_row = &mut parent.pixels[dst_start..dst_start + region_w];
        for (&src, dst) in src_row.iter().zip(dst_row.iter_mut()) {
            let filtered = if no_filter {
                if src.a <= 0.0 {
                    continue;
                }
                src
            } else {
                let f = apply_layer_filter(src, per_pixel_filter);
                if f.a <= 0.0 {
                    continue;
                }
                f
            };
            let scaled = PremulLinearColor {
                r: filtered.r * opacity,
                g: filtered.g * opacity,
                b: filtered.b * opacity,
                a: filtered.a * opacity,
            };
            *dst = blender.blend(scaled, *dst);
        }
    }
    Ok(())
}

/// A transparent premultiplied linear color.
fn transparent() -> PremulLinearColor {
    PremulLinearColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }
}

/// Applies a separable Gaussian blur to one premultiplied linear-light layer.
///
/// Spec: Filter Effects 1 §8.3 — the `blur()` radius is the Gaussian standard
/// deviation, the filter region outside the layer is transparent, and the
/// result is clipped to the layer's bounds. Three box passes approximate the
/// Gaussian (the standard `boxes-for-gauss` construction); premultiplied linear
/// color makes the convolution commute with alpha, so all four channels blur
/// together.
fn blur_layer(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
) -> Result<(), RasterError> {
    blur_layer_with_edge(layer, width, height, radius, false)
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
    // Standard deviation to an odd box width for a three-pass approximation.
    let ideal = (12.0 * radius * radius / 3.0 + 1.0).sqrt();
    #[allow(clippy::cast_possible_truncation)] // ideal is finite and bounded by layer size
    let mut box_width = (ideal.round() as i64) | 1;
    if box_width < 1 {
        box_width = 1;
    }
    Ok(usize::try_from((box_width - 1) / 2).unwrap_or(0))
}

fn blur_layer_with_edge(
    layer: &mut [PremulLinearColor],
    width: u32,
    height: u32,
    radius: f32,
    edge_clamp: bool,
) -> Result<(), RasterError> {
    let box_radius = blur_box_radius(radius)?;
    if box_radius == 0 {
        return Ok(());
    }
    let (Ok(w), Ok(h)) = (usize::try_from(width), usize::try_from(height)) else {
        return Err(RasterError::Validation("layer is too large".into()));
    };
    if w == 0 || h == 0 || layer.len() != w.saturating_mul(h) {
        return Err(RasterError::Validation(
            "blur layer size does not match its bounds".into(),
        ));
    }
    let mut scratch = vec![transparent(); layer.len()];
    for _ in 0..3 {
        box_pass_horizontal(layer, &mut scratch, w, h, box_radius, edge_clamp);
        box_pass_vertical(&scratch, layer, w, h, box_radius, edge_clamp);
    }
    Ok(())
}

/// One horizontal box pass using a sliding window.
fn box_pass_horizontal(
    source: &[PremulLinearColor],
    destination: &mut [PremulLinearColor],
    width: usize,
    height: usize,
    radius: usize,
    edge_clamp: bool,
) {
    if width == 0 {
        return;
    }
    let window = f32::from(u16::try_from(radius.saturating_mul(2).saturating_add(1)).unwrap_or(1));
    let inv_window = 1.0 / window;
    let repeat = exact_u32_to_f32(u32::try_from(radius).unwrap_or(0));
    let last = width.saturating_sub(1);
    for y in 0..height {
        let row = y.saturating_mul(width);
        let src_row = &source[row..row + width];
        let dst_row = &mut destination[row..row + width];
        let mut sum = transparent();
        if edge_clamp {
            let left = src_row[0];
            sum = PremulLinearColor {
                r: left.r * repeat,
                g: left.g * repeat,
                b: left.b * repeat,
                a: left.a * repeat,
            };
            for sample in 0..=radius {
                accumulate(&mut sum, src_row[sample.min(last)]);
            }
        } else {
            for &px in &src_row[..=radius.min(last)] {
                accumulate(&mut sum, px);
            }
        }
        let left = src_row[0];
        let right = src_row[last];
        for (x, dst) in dst_row.iter_mut().enumerate() {
            *dst = PremulLinearColor {
                r: sum.r * inv_window,
                g: sum.g * inv_window,
                b: sum.b * inv_window,
                a: sum.a * inv_window,
            };
            let add_idx = x.saturating_add(radius).saturating_add(1);
            if add_idx < width {
                accumulate(&mut sum, src_row[add_idx]);
            } else if edge_clamp {
                accumulate(&mut sum, right);
            }
            if let Some(removed) = x.checked_sub(radius) {
                subtract(&mut sum, src_row[removed]);
            } else if edge_clamp {
                subtract(&mut sum, left);
            }
        }
    }
}

/// One vertical box pass using a row-major sliding window over column sums.
fn box_pass_vertical(
    source: &[PremulLinearColor],
    destination: &mut [PremulLinearColor],
    width: usize,
    height: usize,
    radius: usize,
    edge_clamp: bool,
) {
    if height == 0 || width == 0 {
        return;
    }
    let window = f32::from(u16::try_from(radius.saturating_mul(2).saturating_add(1)).unwrap_or(1));
    let inv_window = 1.0 / window;
    let repeat = exact_u32_to_f32(u32::try_from(radius).unwrap_or(0));
    let last = height.saturating_sub(1);
    let top_row = &source[0..width];
    let bot_row = &source[last * width..(last + 1) * width];
    let mut col_sums = vec![transparent(); width];
    if edge_clamp {
        for (sum, &top) in col_sums.iter_mut().zip(top_row) {
            *sum = PremulLinearColor {
                r: top.r * repeat,
                g: top.g * repeat,
                b: top.b * repeat,
                a: top.a * repeat,
            };
        }
        for sample in 0..=radius {
            let row = sample.min(last) * width;
            let src_row = &source[row..row + width];
            for (sum, &px) in col_sums.iter_mut().zip(src_row) {
                accumulate(sum, px);
            }
        }
    } else {
        for sample in 0..=radius.min(last) {
            let row = sample * width;
            let src_row = &source[row..row + width];
            for (sum, &px) in col_sums.iter_mut().zip(src_row) {
                accumulate(sum, px);
            }
        }
    }
    for y in 0..height {
        let dst_row = &mut destination[y * width..(y + 1) * width];
        for (dst, &sum) in dst_row.iter_mut().zip(&col_sums) {
            *dst = PremulLinearColor {
                r: sum.r * inv_window,
                g: sum.g * inv_window,
                b: sum.b * inv_window,
                a: sum.a * inv_window,
            };
        }
        let add_idx = y.saturating_add(radius).saturating_add(1);
        if add_idx < height {
            let add_row = &source[add_idx * width..(add_idx + 1) * width];
            for (sum, &px) in col_sums.iter_mut().zip(add_row) {
                accumulate(sum, px);
            }
        } else if edge_clamp {
            for (sum, &px) in col_sums.iter_mut().zip(bot_row) {
                accumulate(sum, px);
            }
        }
        if let Some(removed) = y.checked_sub(radius) {
            let rem_row = &source[removed * width..(removed + 1) * width];
            for (sum, &px) in col_sums.iter_mut().zip(rem_row) {
                subtract(sum, px);
            }
        } else if edge_clamp {
            for (sum, &px) in col_sums.iter_mut().zip(top_row) {
                subtract(sum, px);
            }
        }
    }
}

fn accumulate(sum: &mut PremulLinearColor, pixel: PremulLinearColor) {
    sum.r += pixel.r;
    sum.g += pixel.g;
    sum.b += pixel.b;
    sum.a += pixel.a;
}

fn subtract(sum: &mut PremulLinearColor, pixel: PremulLinearColor) {
    sum.r -= pixel.r;
    sum.g -= pixel.g;
    sum.b -= pixel.b;
    sum.a -= pixel.a;
}

/// Per-pixel layer filters (`invert()` and `grayscale()`) run on straight
/// gamma-encoded sRGB while preserving alpha. Identity amounts skip the
/// transfer so samples stay bit-exact.
///
/// Spec: CSS Filter Effects Module Level 1 §6 and §9.3.
fn apply_layer_filter(
    src: PremulLinearColor,
    filter: crate::scene::LayerFilter,
) -> PremulLinearColor {
    if src.a <= 0.0 {
        return src;
    }
    let map_rgb = |f: &dyn Fn(f32, f32, f32) -> (f32, f32, f32)| {
        let (sr, sg, sb) = f(src.r / src.a, src.g / src.a, src.b / src.a);
        PremulLinearColor {
            r: sr * src.a,
            g: sg * src.a,
            b: sb * src.a,
            a: src.a,
        }
    };
    match filter {
        crate::scene::LayerFilter::None | crate::scene::LayerFilter::Blur { .. } => src,
        crate::scene::LayerFilter::Invert { amount } => map_rgb(&|r, g, b| {
            (
                crate::color::invert_channel(r, amount),
                crate::color::invert_channel(g, amount),
                crate::color::invert_channel(b, amount),
            )
        }),
        crate::scene::LayerFilter::Grayscale { amount } => {
            map_rgb(&|r, g, b| crate::color::grayscale_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Brightness { amount } => {
            map_rgb(&|r, g, b| crate::color::brightness_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Contrast { amount } => {
            map_rgb(&|r, g, b| crate::color::contrast_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Saturate { amount } => {
            map_rgb(&|r, g, b| crate::color::saturate_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::Sepia { amount } => {
            map_rgb(&|r, g, b| crate::color::sepia_rgb(r, g, b, amount))
        }
        crate::scene::LayerFilter::HueRotate { degrees } => {
            map_rgb(&|r, g, b| crate::color::hue_rotate_rgb(r, g, b, degrees))
        }
        crate::scene::LayerFilter::Opacity { amount } => {
            let k = amount.clamp(0.0, 1.0);
            PremulLinearColor {
                r: src.r * k,
                g: src.g * k,
                b: src.b * k,
                a: src.a * k,
            }
        }
    }
}

fn draw_solid_rect(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) {
    if rect.is_empty() || color.a <= 0.0 {
        return;
    }
    // A solid box is a browser background/border rectangle: snap it to the
    // device pixel grid so its edges are hard instead of blended (see
    // [`Rect::pixel_snap`]). Clips stay analytic, so `effective` still carries
    // fractional edges when a fractional clip cuts the box.
    let rect = rect.pixel_snap();
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return;
        };
        intersection
    } else {
        rect
    };
    let Some((x0, y0, x1, y1)) = effective.pixel_bounds(width, height) else {
        return;
    };
    let Some((x0, y0, x1, y1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return;
    };
    let premul = PremulLinearColor::from_straight(color);
    let opaque_clamped = (color.a >= 1.0).then_some(PremulLinearColor {
        r: premul.r.clamp(0.0, 1.0),
        g: premul.g.clamp(0.0, 1.0),
        b: premul.b.clamp(0.0, 1.0),
        a: 1.0,
    });
    let fb_w = framebuffer.width as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x0 = (effective.x0.ceil().max(0.0) as u32).clamp(x0, x1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x1 = (effective.x1.floor().max(0.0) as u32).clamp(inner_x0, x1);
    for y in y0..y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        let oy = axis_coverage(effective.y0, effective.y1, center_y);
        if oy <= 0.0 {
            continue;
        }
        let row_start = ((y - framebuffer.oy) as usize) * fb_w;
        let dst_row = &mut framebuffer.pixels[row_start..row_start + fb_w];
        let full_y = (oy - 1.0).abs() == 0.0;
        if full_y && inner_x0 < inner_x1 {
            for x in x0..inner_x0 {
                let cov = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
            let lx0 = (inner_x0 - framebuffer.ox) as usize;
            let lx1 = (inner_x1 - framebuffer.ox) as usize;
            if let Some(fill) = opaque_clamped {
                dst_row[lx0..lx1].fill(fill);
            } else {
                for dst in &mut dst_row[lx0..lx1] {
                    *dst = blender.blend(premul, *dst);
                }
            }
            for x in inner_x1..x1 {
                let cov = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
        } else {
            for x in x0..x1 {
                let ox = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                let cov = ox * oy;
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
        }
    }
}

/// Draws one axis-aligned solid or gradient box.
///
/// The box snaps to the device pixel grid first ([`Rect::pixel_snap`]), so the
/// coverage test below only ever returns `0.0` or `1.0` for the box edges and a
/// flat box paints hard-edged pixels exactly like a browser background. Clips
/// stay analytic so a fractional overflow clip keeps its sub-pixel edge.
fn rasterize_rect(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    clip: Option<Rect>,
    color_at: impl Fn(f32, f32) -> LinearColor,
) {
    if rect.is_empty() {
        return;
    }
    let snapped = rect.pixel_snap();
    let effective = if let Some(clip) = clip {
        let Some(intersection) = snapped.intersection(clip) else {
            return;
        };
        intersection
    } else {
        snapped
    };
    let Some((x0, y0, x1, y1)) = effective.pixel_bounds(width, height) else {
        return;
    };
    let Some((x0, y0, x1, y1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return;
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            let center_y = exact_u32_to_f32(y) + 0.5;
            let coverage = rect_coverage(effective, center_x, center_y);
            if coverage == 0.0 {
                continue;
            }
            let color = PremulLinearColor::from_straight(color_at(center_x, center_y))
                .scaled_coverage(coverage);
            framebuffer.blend_pixel(x, y, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_path(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    segments: &[LineSegment],
    fill_rule: FillRule,
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    let region = framebuffer.bounds();
    if region.is_none() {
        return Ok(());
    }
    let premul = PremulLinearColor::from_straight(color);
    visit_path_coverage(
        segments,
        fill_rule,
        clip,
        width,
        height,
        region,
        |x, y, coverage| {
            framebuffer.blend_pixel_with(x, y, premul.scaled_coverage(coverage), blender);
            Ok(())
        },
    )
}

fn visit_path_coverage(
    segments: &[LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: Option<PixelBounds>,
    mut on_pixel: impl FnMut(u32, u32, f32) -> Result<(), RasterError>,
) -> Result<(), RasterError> {
    if segments.is_empty() {
        return Ok(());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for segment in segments {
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
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(());
        };
        bounds = intersection;
    }
    let Some((mut x0, mut y0, mut x1, mut y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(());
    };
    if let Some(region) = region {
        let Some(clamped) = region.intersection(PixelBounds { x0, y0, x1, y1 }) else {
            return Ok(());
        };
        x0 = clamped.x0;
        y0 = clamped.y0;
        x1 = clamped.x1;
        y1 = clamped.y1;
    }

    // Per-scanline active edge filtering + exact scanline-gap interior fill:
    // On each sub-scanline `py`, every segment crossing `x_cross` and any clip
    // edge marks a tiny `[floor(e - eps)..=floor(e + eps)]` boundary interval
    // evaluated per subpixel via `sample_is_filled_refs`. Every strictly
    // interior gap between boundary intervals has constant winding and clip
    // state across all 8 subpixels per pixel, so one midpoint evaluation fills
    // the entire span bit-identically to evaluating every subpixel.
    let samples = usize::try_from(REFERENCE_SAMPLES_PER_AXIS)
        .unwrap_or(1)
        .max(1);
    let mut active: Vec<Vec<&LineSegment>> = vec![Vec::new(); samples];
    let sample_count = REFERENCE_SAMPLES_PER_AXIS.saturating_mul(REFERENCE_SAMPLES_PER_AXIS);
    let row_len = usize::try_from(x1.saturating_sub(x0)).unwrap_or(0);
    if row_len == 0 {
        return Ok(());
    }
    let mut row_cov = vec![0_u32; row_len];
    let mut special: Vec<(u32, u32)> = Vec::new();
    let inv_samples = 1.0 / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
    let inv_sample_count = 1.0 / exact_u32_to_f32(sample_count);

    for y in y0..y1 {
        row_cov.fill(0);
        for (sample_y, bucket) in active.iter_mut().enumerate() {
            let sample_y_u32 = u32::try_from(sample_y).unwrap_or(0);
            let py = exact_u32_to_f32(y) + (exact_u32_to_f32(sample_y_u32) + 0.5) * inv_samples;
            bucket.clear();
            if clip.is_some_and(|c| py < c.y0 || py >= c.y1) {
                continue;
            }
            for segment in segments {
                let crosses = match fill_rule {
                    FillRule::NonZero => {
                        let (edge_y0, edge_y1) = (segment.from.y, segment.to.y);
                        (edge_y0 <= py && edge_y1 > py) || (edge_y1 <= py && edge_y0 > py)
                    }
                    FillRule::EvenOdd => (segment.from.y <= py) != (segment.to.y <= py),
                };
                if crosses {
                    bucket.push(segment);
                }
            }
            if !bucket.is_empty() {
                accumulate_subscanline(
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
        for (col, &covered) in row_cov.iter().enumerate() {
            if covered == 0 {
                continue;
            }
            let coverage = exact_u32_to_f32(covered) * inv_sample_count;
            let x = x0 + u32::try_from(col).unwrap_or(0);
            on_pixel(x, y, coverage)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn accumulate_subscanline(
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
    for segment in bucket {
        let dy = segment.to.y - segment.from.y;
        if dy != 0.0 {
            let x_cross =
                segment.from.x + ((py - segment.from.y) * (segment.to.x - segment.from.x)) / dy;
            push_event(x_cross, special);
        }
    }
    if let Some(c) = clip {
        push_event(c.x0, special);
        push_event(c.x1, special);
    }
    special.sort_unstable_by_key(|&(lo, _)| lo);

    let mut cursor = x0;
    let mut idx = 0usize;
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
            if in_clip && sample_is_filled_refs(mid_x, py, bucket, fill_rule) {
                let start = (cursor - x0) as usize;
                let end = (lo - x0) as usize;
                for cov in &mut row_cov[start..end] {
                    *cov += REFERENCE_SAMPLES_PER_AXIS;
                }
            }
        }
        let sp_lo = lo.max(cursor);
        for x in sp_lo..hi {
            let mut hits = 0_u32;
            for sample_x in 0..REFERENCE_SAMPLES_PER_AXIS {
                let px = exact_u32_to_f32(x) + (exact_u32_to_f32(sample_x) + 0.5) * inv_samples;
                let in_clip = clip.is_none_or(|c| px >= c.x0 && px < c.x1);
                if in_clip && sample_is_filled_refs(px, py, bucket, fill_rule) {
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
        if in_clip && sample_is_filled_refs(mid_x, py, bucket, fill_rule) {
            let start = (cursor - x0) as usize;
            for cov in &mut row_cov[start..] {
                *cov += REFERENCE_SAMPLES_PER_AXIS;
            }
        }
    }
}

/// Origin and width of the coverage buffer that holds one glyph run.
struct CoverageSpan {
    column: u32,
    row: u32,
    width: u32,
}

/// One glyph mask placed on the device grid, clipped to the framebuffer.
struct PlacedGlyph<'a> {
    mask: &'a crate::glyph::GlyphMask,
    origin_x: f32,
    origin_y: f32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// Composites one placed glyph run over the framebuffer.
///
/// Masks in one run share a uniform color (group opacity is already baked into
/// that color by the painter). Their coverages are source-over combined first,
/// then the color blends once. Blending each glyph on its own would source-over
/// the group opacity at every overlap.
///
/// Each mask is sampled bilinearly at the destination pixel centers, so a
/// fractional pen position keeps its subpixel phase instead of snapping to a whole
/// pixel (see [`crate::glyph`]).
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); CSS Color 3 §3.2
/// (opacity applies to the element as one group).
fn rasterize_glyph_run(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    glyphs: &[GlyphPlacement],
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    let mut placed = Vec::new();
    for glyph in glyphs {
        if let Some(span) = place_glyph(glyph, clip, width, height)? {
            placed.push(span);
        }
    }
    let Some((x0, y0, x1, y1)) = union_span(&placed) else {
        return Ok(());
    };
    let Some((cx0, cy0, cx1, cy1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return Ok(());
    };
    let premultiplied = PremulLinearColor::from_straight(color);
    // A zero-alpha run cannot change a pixel. Non-finite origins were already rejected.
    if premultiplied.a <= 0.0 {
        return Ok(());
    }
    let span_w = x1 - x0;
    let span_h = y1 - y0;
    let len = usize::try_from(span_w)
        .ok()
        .and_then(|w| usize::try_from(span_h).ok()?.checked_mul(w))
        .ok_or_else(|| RasterError::Validation("glyph coverage buffer overflows usize".into()))?;
    let mut coverage = vec![0.0_f32; len];
    let span = CoverageSpan {
        column: x0,
        row: y0,
        width: span_w,
    };
    for glyph in &placed {
        accumulate_glyph_coverage(&mut coverage, &span, glyph, clip)?;
    }
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            let sample = coverage_at(&coverage, x - x0, y - y0, span_w)?;
            if sample == 0.0 {
                continue;
            }
            framebuffer.blend_pixel_with(x, y, premultiplied.scaled_coverage(sample), blender);
        }
    }
    Ok(())
}

/// Resolves one glyph onto the pixels it can touch.
///
/// Empty masks are skipped. A non-finite pen is rejected before any pixel is written.
fn place_glyph(
    glyph: &GlyphPlacement,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<Option<PlacedGlyph<'_>>, RasterError> {
    let mask = glyph.mask.as_ref();
    if mask.is_empty() {
        return Ok(None);
    }
    let origin_x = glyph.x + mask_offset(mask.left);
    let origin_y = glyph.y + mask_offset(mask.top);
    if !origin_x.is_finite() || !origin_y.is_finite() {
        return Err(RasterError::Validation(
            "glyph placement resolves to a non-finite origin".into(),
        ));
    }
    let mut bounds = Rect {
        x0: origin_x - 1.0,
        y0: origin_y - 1.0,
        x1: origin_x + exact_u32_to_f32(mask.width) + 1.0,
        y1: origin_y + exact_u32_to_f32(mask.height) + 1.0,
    };
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(None);
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(None);
    };
    Ok(Some(PlacedGlyph {
        mask,
        origin_x,
        origin_y,
        x0,
        y0,
        x1,
        y1,
    }))
}

/// Pixel span covering every placed glyph. `None` when nothing was placed.
fn union_span(placed: &[PlacedGlyph<'_>]) -> Option<(u32, u32, u32, u32)> {
    let first = placed.first()?;
    let mut x0 = first.x0;
    let mut y0 = first.y0;
    let mut x1 = first.x1;
    let mut y1 = first.y1;
    for glyph in placed.iter().skip(1) {
        x0 = x0.min(glyph.x0);
        y0 = y0.min(glyph.y0);
        x1 = x1.max(glyph.x1);
        y1 = y1.max(glyph.y1);
    }
    Some((x0, y0, x1, y1))
}

/// Source-over one glyph's mask into the run's coverage buffer.
///
/// `acc = acc + c * (1 - acc)`. Identical ink is commutative, so glyph order does
/// not change the combined coverage of one uniform color.
fn accumulate_glyph_coverage(
    coverage: &mut [f32],
    span: &CoverageSpan,
    glyph: &PlacedGlyph<'_>,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    for y in glyph.y0..glyph.y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
            continue;
        }
        for x in glyph.x0..glyph.x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            if clip.is_some_and(|clip| center_x < clip.x0 || center_x >= clip.x1) {
                continue;
            }
            let sample = glyph
                .mask
                .sample(center_x - glyph.origin_x, center_y - glyph.origin_y);
            if sample == 0.0 {
                continue;
            }
            let slot = coverage_slot(coverage, x - span.column, y - span.row, span.width)?;
            *slot += sample * (1.0 - *slot);
        }
    }
    Ok(())
}

/// Coverage stored for one pixel of the run's union span.
fn coverage_at(
    coverage: &[f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get(index).copied().ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

/// Mutable coverage for one pixel of the run's union span.
fn coverage_slot(
    coverage: &mut [f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<&mut f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get_mut(index).ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

fn coverage_index(local_x: u32, local_y: u32, span_w: u32) -> Result<usize, RasterError> {
    let x = usize::try_from(local_x)
        .map_err(|_| RasterError::Validation("glyph coverage x does not fit usize".into()))?;
    let y = usize::try_from(local_y)
        .map_err(|_| RasterError::Validation("glyph coverage y does not fit usize".into()))?;
    let width = usize::try_from(span_w)
        .map_err(|_| RasterError::Validation("glyph coverage width does not fit usize".into()))?;
    y.checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .ok_or_else(|| RasterError::Validation("glyph coverage index overflows usize".into()))
}

/// Converts a mask offset to binary32. Mask edges are bounded by the atlas, so the
/// integer is exactly representable.
#[inline]
fn mask_offset(value: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // bounded by the glyph atlas edge limit
    let converted = value as f32;
    converted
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
fn rasterize_image(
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

/// Draws one display-list command into the working framebuffer.
///
/// Split from [`CpuRasterizer::rasterize`] so the top-level loop stays a
/// readable dispatch instead of one long function.
fn draw_command(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    command: &DisplayCommand,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, color, clip } => {
            draw_solid_rect(framebuffer, width, height, *rect, *color, *clip, blender);
        }
        DisplayCommand::LinearGradientRect {
            rect,
            gradient,
            clip,
        } => {
            draw_linear_gradient_rect(framebuffer, width, height, *rect, gradient, *clip)?;
        }
        DisplayCommand::FillPath {
            path,
            fill_rule,
            color,
            clip,
        } => {
            let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
            rasterize_path(
                framebuffer,
                width,
                height,
                &segments,
                *fill_rule,
                *color,
                *clip,
                blender,
            )?;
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
            draw_fill_gradient(
                framebuffer,
                width,
                height,
                path,
                *fill_rule,
                *kind,
                stops,
                *repeating,
                *space,
                *clip,
            )?;
        }
        DisplayCommand::BackdropFilter {
            rect,
            mask,
            filters,
            clip,
        } => rasterize_backdrop_filter(
            framebuffer,
            width,
            height,
            *rect,
            mask.as_ref(),
            filters,
            *clip,
        )?,
        DisplayCommand::GlyphRun {
            glyphs,
            color,
            clip,
        } => {
            rasterize_glyph_run(framebuffer, width, height, glyphs, *color, *clip, blender)?;
        }
        DisplayCommand::Image { .. } | DisplayCommand::RepeatedImage { .. } => {
            draw_image_command(framebuffer, width, height, command, blender)?;
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => {
            return Err(RasterError::Validation(
                "opacity and clip layers are applied around drawing commands".into(),
            ));
        }
    }
    Ok(())
}

fn draw_image_command(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    command: &DisplayCommand,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    match command {
        DisplayCommand::Image {
            rect,
            image,
            opacity,
            clip,
        } => rasterize_image(
            framebuffer,
            width,
            height,
            *rect,
            None,
            image,
            *opacity,
            *clip,
            blender,
        ),
        DisplayCommand::RepeatedImage {
            rect,
            tile,
            image,
            opacity,
            clip,
        } => rasterize_image(
            framebuffer,
            width,
            height,
            *rect,
            Some(*tile),
            image,
            *opacity,
            *clip,
            blender,
        ),
        _ => Ok(()),
    }
}

fn draw_linear_gradient_rect(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    gradient: &crate::scene::LinearGradient,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    gradient.validate()?;
    rasterize_rect(framebuffer, width, height, rect, clip, |x, y| {
        gradient_color(
            gradient.x0,
            gradient.y0,
            gradient.x1,
            gradient.y1,
            gradient.start_color,
            gradient.end_color,
            gradient.start_pos,
            gradient.end_pos,
            gradient.interpolation,
            x,
            y,
        )
    });
    Ok(())
}

fn copy_backdrop_region(
    framebuffer: &LayerSurface,
    src: PixelBounds,
) -> Result<(Vec<PremulLinearColor>, usize), RasterError> {
    let sw = src.x1 - src.x0;
    let sh = src.y1 - src.y0;
    let buf_width = usize::try_from(sw)
        .map_err(|_| RasterError::Validation("backdrop width does not fit usize".into()))?;
    let buf_height = usize::try_from(sh)
        .map_err(|_| RasterError::Validation("backdrop height does not fit usize".into()))?;
    let mut buf = Vec::with_capacity(buf_width.saturating_mul(buf_height));
    if src.x0 >= framebuffer.ox
        && src.x1 <= framebuffer.ox + framebuffer.width
        && src.y0 >= framebuffer.oy
        && src.y1 <= framebuffer.oy + framebuffer.height
    {
        let fb_w = framebuffer.width as usize;
        let local_x0 = (src.x0 - framebuffer.ox) as usize;
        for py in src.y0..src.y1 {
            let row_start = ((py - framebuffer.oy) as usize) * fb_w + local_x0;
            buf.extend_from_slice(&framebuffer.pixels[row_start..row_start + buf_width]);
        }
    } else {
        for py in src.y0..src.y1 {
            for px in src.x0..src.x1 {
                buf.push(framebuffer.pixel(px, py).unwrap_or_else(transparent));
            }
        }
    }
    Ok((buf, buf_width))
}

fn rasterize_backdrop_filter(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    mask: Option<&crate::path::Path>,
    filters: &[crate::scene::LayerFilter],
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let Some((dst, src)) = backdrop_bounds(rect, filters, clip, width, height) else {
        return Ok(());
    };
    let Some(dst_clamped) = framebuffer.bounds().and_then(|fb| fb.intersection(dst)) else {
        return Ok(());
    };
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return Ok(());
        };
        intersection
    } else {
        rect
    };
    let (sx0, sy0, sw, sh) = (src.x0, src.y0, src.x1 - src.x0, src.y1 - src.y0);
    let (mut buf, buf_width) = copy_backdrop_region(framebuffer, src)?;
    for &filter in filters {
        match filter {
            crate::scene::LayerFilter::Blur { radius } => {
                blur_layer_with_edge(&mut buf, sw, sh, radius, true)?;
            }
            other => {
                for px in &mut buf {
                    *px = apply_layer_filter(*px, other);
                }
            }
        }
    }
    let write_back = |fb: &mut LayerSurface, x: u32, y: u32, cov: f32| {
        if cov <= 0.0 {
            return;
        }
        let Some(orig) = fb.pixel(x, y) else {
            return;
        };
        let buf_idx = ((y - sy0) as usize) * buf_width + ((x - sx0) as usize);
        let filtered = buf[buf_idx];
        let inv = 1.0 - cov;
        fb.set_pixel(
            x,
            y,
            PremulLinearColor {
                r: orig.r * inv + filtered.r * cov,
                g: orig.g * inv + filtered.g * cov,
                b: orig.b * inv + filtered.b * cov,
                a: orig.a * inv + filtered.a * cov,
            },
        );
    };
    if let Some(path) = mask {
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        visit_path_coverage(
            &segments,
            FillRule::NonZero,
            Some(effective),
            width,
            height,
            Some(dst_clamped),
            |x, y, cov| {
                write_back(framebuffer, x, y, cov);
                Ok(())
            },
        )?;
    } else {
        for y in dst_clamped.y0..dst_clamped.y1 {
            for x in dst_clamped.x0..dst_clamped.x1 {
                let cx = exact_u32_to_f32(x) + 0.5;
                let cy = exact_u32_to_f32(y) + 0.5;
                let cov = rect_coverage(effective, cx, cy);
                write_back(framebuffer, x, y, cov);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_fill_gradient(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    path: &Path,
    fill_rule: FillRule,
    kind: crate::scene::GradientKind,
    stops: &[crate::scene::GradientStop],
    repeating: bool,
    space: crate::scene::GradientSpace,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    let region = framebuffer.bounds();
    if region.is_none() {
        return Ok(());
    }
    let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    visit_path_coverage(
        &segments,
        fill_rule,
        clip,
        width,
        height,
        region,
        |x, y, coverage| {
            let cx = exact_u32_to_f32(x) + 0.5;
            let cy = exact_u32_to_f32(y) + 0.5;
            let color = sample_multi_gradient(kind, stops, repeating, space, cx, cy);
            framebuffer.blend_pixel(
                x,
                y,
                PremulLinearColor::from_straight(color).scaled_coverage(coverage),
            );
            Ok(())
        },
    )
}

fn sample_multi_gradient(
    kind: crate::scene::GradientKind,
    stops: &[crate::scene::GradientStop],
    repeating: bool,
    space: crate::scene::GradientSpace,
    x: f32,
    y: f32,
) -> LinearColor {
    if stops.is_empty() {
        return LinearColor::TRANSPARENT;
    }
    let mut t = match kind {
        crate::scene::GradientKind::Linear { x0, y0, x1, y1 } => {
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len_sq = dx * dx + dy * dy;
            if len_sq == 0.0 {
                1.0
            } else {
                ((x - x0) * dx + (y - y0) * dy) / len_sq
            }
        }
        crate::scene::GradientKind::Radial { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                if (x - cx).abs() < 1e-6 && (y - cy).abs() < 1e-6 {
                    0.0
                } else {
                    1.0
                }
            } else {
                let nx = (x - cx) / rx;
                let ny = (y - cy) / ry;
                (nx * nx + ny * ny).sqrt()
            }
        }
        crate::scene::GradientKind::Conic { cx, cy, angle_rad } => {
            let raw = (x - cx).atan2(-(y - cy)) - angle_rad;
            raw.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU
        }
    };
    let first = stops[0].offset;
    let last = stops[stops.len() - 1].offset;
    if repeating {
        let span = last - first;
        if span > 1e-6 {
            t = first + (t - first).rem_euclid(span);
        } else {
            return stops[stops.len() - 1].color;
        }
    }
    if t <= first {
        return stops[0].color;
    }
    if t >= last {
        return stops[stops.len() - 1].color;
    }
    let end_idx = stops.partition_point(|s| s.offset <= t);
    if end_idx == 0 {
        return stops[0].color;
    }
    if end_idx >= stops.len() {
        return stops[stops.len() - 1].color;
    }
    let s0 = stops[end_idx - 1];
    let s1 = stops[end_idx];
    let local_t = if s1.offset > s0.offset {
        ((t - s0.offset) / (s1.offset - s0.offset)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    interpolate_gradient_colors(s0.color, s1.color, local_t, space)
}

fn interpolate_gradient_colors(
    start: LinearColor,
    end: LinearColor,
    factor: f32,
    space: crate::scene::GradientSpace,
) -> LinearColor {
    let alpha = start.a + (end.a - start.a) * factor;
    if alpha <= 0.0 {
        return LinearColor::TRANSPARENT;
    }
    match space {
        crate::scene::GradientSpace::Srgb | crate::scene::GradientSpace::LinearSrgb => {
            let encoded = space == crate::scene::GradientSpace::Srgb;
            let encode_premul = |c: LinearColor| {
                let (red, green, blue) = if encoded {
                    (srgb_encode(c.r), srgb_encode(c.g), srgb_encode(c.b))
                } else {
                    (c.r, c.g, c.b)
                };
                [red * c.a, green * c.a, blue * c.a]
            };
            let first = encode_premul(start);
            let second = encode_premul(end);
            let channel = |idx: usize| {
                let straight = (first[idx] + (second[idx] - first[idx]) * factor) / alpha;
                if encoded {
                    srgb_decode(straight)
                } else {
                    straight
                }
            };
            LinearColor {
                r: channel(0),
                g: channel(1),
                b: channel(2),
                a: alpha,
            }
        }
        crate::scene::GradientSpace::Oklab => {
            let [l0, a0, b0] = linear_srgb_to_oklab(start.r, start.g, start.b);
            let [l1, a1, b1] = linear_srgb_to_oklab(end.r, end.g, end.b);
            let pl0 = l0 * start.a;
            let pa0 = a0 * start.a;
            let pb0 = b0 * start.a;
            let pl1 = l1 * end.a;
            let pa1 = a1 * end.a;
            let pb1 = b1 * end.a;
            let lightness = (pl0 + (pl1 - pl0) * factor) / alpha;
            let ca = (pa0 + (pa1 - pa0) * factor) / alpha;
            let cb = (pb0 + (pb1 - pb0) * factor) / alpha;
            let (red, green, blue) = oklab_to_linear_srgb(lightness, ca, cb);
            LinearColor {
                r: red.clamp(0.0, 1.0),
                g: green.clamp(0.0, 1.0),
                b: blue.clamp(0.0, 1.0),
                a: alpha,
            }
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn linear_srgb_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = 0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b;
    let m = 0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b;
    let s = 0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b;
    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();
    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

fn oklab_to_linear_srgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let lv = l_ * l_ * l_;
    let mv = m_ * m_ * m_;
    let sv = s_ * s_ * s_;
    (
        4.076_741_7 * lv - 3.307_711_6 * mv + 0.230_969_94 * sv,
        -1.268_438 * lv + 2.609_757_4 * mv - 0.341_319_38 * sv,
        -0.004_196_086 * lv - 0.703_418_6 * mv + 1.707_614_7 * sv,
    )
}

/// Porter-Duff source-over performed in sRGB-encoded space.
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); the CSS
/// compositing color space defaults to sRGB, so a translucent gray over
/// white is `0.4*102 + 0.6*255 = 194` (WPT `hsla-clamp`), not the
/// linear-light `211` a linear blend would produce. Transparent pixels keep
/// the canonical transparent-black form.
#[inline]
fn hash_color_bits(bits: [u32; 4]) -> usize {
    let h = bits[0] ^ bits[1].rotate_left(7) ^ bits[2].rotate_left(13) ^ bits[3].rotate_left(21);
    (h.wrapping_mul(0x9E37_79B9) >> 24) as usize
}

#[derive(Clone, Copy)]
struct BlendCacheEntry {
    src_bits: [u32; 4],
    dst_bits: [u32; 4],
    out: PremulLinearColor,
    valid: bool,
}

/// Hoisted-LUT, 256-entry direct-mapped sRGB source-over blender bit-identical
/// to [`composite_srgb`]. Eliminates per-pixel `OnceLock` checks and redundant
/// sRGB transfer evaluations across shadows, solid fills, and glyph runs.
struct SrgbBlender {
    enc_lut: &'static [f32; crate::color::SRGB_LUT_LEN],
    dec_lut: &'static [f32; crate::color::SRGB_LUT_LEN],
    last_pair: Option<([u32; 4], [u32; 4])>,
    last_out: PremulLinearColor,
    pair_cache: [BlendCacheEntry; 256],
    last_dst: Option<[u32; 4]>,
    last_dst_enc: (f32, f32, f32),
    last_dst_a: f32,
}

impl SrgbBlender {
    #[inline]
    fn new() -> Self {
        Self {
            enc_lut: crate::color::srgb_encode_sqrt_lut(),
            dec_lut: crate::color::srgb_decode_lut(),
            last_pair: None,
            last_out: transparent(),
            pair_cache: [BlendCacheEntry {
                src_bits: [0; 4],
                dst_bits: [0; 4],
                out: transparent(),
                valid: false,
            }; 256],
            last_dst: None,
            last_dst_enc: (0.0, 0.0, 0.0),
            last_dst_a: 0.0,
        }
    }

    #[inline]
    fn color_bits(c: PremulLinearColor) -> [u32; 4] {
        [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
    }

    #[inline]
    fn blend(&mut self, src: PremulLinearColor, dst: PremulLinearColor) -> PremulLinearColor {
        if src.a <= 0.0 {
            return dst;
        }
        if src.a >= 1.0 {
            return PremulLinearColor {
                r: src.r.clamp(0.0, 1.0),
                g: src.g.clamp(0.0, 1.0),
                b: src.b.clamp(0.0, 1.0),
                a: 1.0,
            };
        }
        if dst.a <= 0.0 {
            let src_a = src.a.clamp(0.0, 1.0);
            return PremulLinearColor {
                r: src.r.clamp(0.0, src_a),
                g: src.g.clamp(0.0, src_a),
                b: src.b.clamp(0.0, src_a),
                a: src_a,
            };
        }
        let src_bits = Self::color_bits(src);
        let dst_bits = Self::color_bits(dst);
        if self.last_pair == Some((src_bits, dst_bits)) {
            return self.last_out;
        }
        let slot = hash_color_bits([
            src_bits[0] ^ dst_bits[0],
            src_bits[1] ^ dst_bits[1],
            src_bits[2] ^ dst_bits[2],
            src_bits[3] ^ dst_bits[3],
        ]);
        let cached = self.pair_cache[slot];
        if cached.valid && cached.src_bits == src_bits && cached.dst_bits == dst_bits {
            self.last_pair = Some((src_bits, dst_bits));
            self.last_out = cached.out;
            return cached.out;
        }
        let src_a = src.a.clamp(0.0, 1.0);
        let inv_src_a = 1.0 / src_a;
        let sr = crate::color::srgb_encode_with_lut(src.r * inv_src_a, self.enc_lut);
        let sg = crate::color::srgb_encode_with_lut(src.g * inv_src_a, self.enc_lut);
        let sb = crate::color::srgb_encode_with_lut(src.b * inv_src_a, self.enc_lut);
        let (dr, dg, db, dst_a) = if self.last_dst == Some(dst_bits) {
            (
                self.last_dst_enc.0,
                self.last_dst_enc.1,
                self.last_dst_enc.2,
                self.last_dst_a,
            )
        } else {
            let da = dst.a.clamp(0.0, 1.0);
            let inv_da = 1.0 / da;
            let enc = (
                crate::color::srgb_encode_with_lut(dst.r * inv_da, self.enc_lut),
                crate::color::srgb_encode_with_lut(dst.g * inv_da, self.enc_lut),
                crate::color::srgb_encode_with_lut(dst.b * inv_da, self.enc_lut),
            );
            self.last_dst = Some(dst_bits);
            self.last_dst_enc = enc;
            self.last_dst_a = da;
            (enc.0, enc.1, enc.2, da)
        };
        let dst_weight = dst_a * (1.0 - src_a);
        let out_a = src_a + dst_weight;
        let out = if out_a <= 0.0 {
            transparent()
        } else {
            let inv_out_a = 1.0 / out_a;
            let or = (sr * src_a + dr * dst_weight) * inv_out_a;
            let og = (sg * src_a + dg * dst_weight) * inv_out_a;
            let ob = (sb * src_a + db * dst_weight) * inv_out_a;
            PremulLinearColor {
                r: crate::color::srgb_decode_with_lut(or, self.dec_lut) * out_a,
                g: crate::color::srgb_decode_with_lut(og, self.dec_lut) * out_a,
                b: crate::color::srgb_decode_with_lut(ob, self.dec_lut) * out_a,
                a: out_a,
            }
        };
        self.pair_cache[slot] = BlendCacheEntry {
            src_bits,
            dst_bits,
            out,
            valid: true,
        };
        self.last_pair = Some((src_bits, dst_bits));
        self.last_out = out;
        out
    }
}

#[inline]
fn composite_srgb(src: PremulLinearColor, dst: PremulLinearColor) -> PremulLinearColor {
    if src.a <= 0.0 {
        return dst;
    }
    if src.a >= 1.0 {
        return PremulLinearColor {
            r: src.r.clamp(0.0, 1.0),
            g: src.g.clamp(0.0, 1.0),
            b: src.b.clamp(0.0, 1.0),
            a: 1.0,
        };
    }
    if dst.a <= 0.0 {
        let src_a = src.a.clamp(0.0, 1.0);
        return PremulLinearColor {
            r: src.r.clamp(0.0, src_a),
            g: src.g.clamp(0.0, src_a),
            b: src.b.clamp(0.0, src_a),
            a: src_a,
        };
    }
    // Straighten both sides; a zero alpha carries no color by construction.
    let src_a = src.a.clamp(0.0, 1.0);
    let inv_src_a = 1.0 / src_a;
    let (sr, sg, sb) = (
        crate::color::srgb_encode(src.r * inv_src_a),
        crate::color::srgb_encode(src.g * inv_src_a),
        crate::color::srgb_encode(src.b * inv_src_a),
    );
    let dst_a = dst.a.clamp(0.0, 1.0);
    let inv_dst_a = 1.0 / dst_a;
    let (dr, dg, db) = (
        crate::color::srgb_encode(dst.r * inv_dst_a),
        crate::color::srgb_encode(dst.g * inv_dst_a),
        crate::color::srgb_encode(dst.b * inv_dst_a),
    );
    let inv_src = 1.0 - src_a;
    let dst_weight = dst_a * inv_src;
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
    let or = (sr * src_a + dr * dst_weight) * inv_out_a;
    let og = (sg * src_a + dg * dst_weight) * inv_out_a;
    let ob = (sb * src_a + db * dst_weight) * inv_out_a;
    PremulLinearColor {
        r: crate::color::srgb_decode(or) * out_a,
        g: crate::color::srgb_decode(og) * out_a,
        b: crate::color::srgb_decode(ob) * out_a,
        a: out_a,
    }
}

/// Conservative pixel footprint overlap for an axis-aligned rectangle.
///
/// `center_x`/`center_y` are the center coordinates of a unit square pixel.
/// This is the analytic area test: box edges are snapped to whole pixels before
/// it runs ([`Rect::pixel_snap`]), so it returns `1.0` or `0.0` for them, while
/// a fractional clip edge or a transformed rectangle still gets real coverage.
#[must_use]
pub fn rect_coverage(rect: Rect, center_x: f32, center_y: f32) -> f32 {
    let overlap_x = axis_coverage(rect.x0, rect.x1, center_x);
    let overlap_y = axis_coverage(rect.y0, rect.y1, center_y);
    overlap_x * overlap_y
}

fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    (edge1.min(hi) - edge0.max(lo)).clamp(0.0, 1.0)
}

/// Deterministic two-stop linear-gradient interpolation at a pixel center.
///
/// Spec: CSS Images 3 §3.1 (the color at a point on the gradient line),
/// CSS Images 3 §3.2 (stop positions along the line), and CSS Color 4 §12.2
/// (interpolation is premultiplied by alpha, in the named interpolation
/// space). Stop positions are fractions of the whole gradient line and may
/// lie outside `[0, 1]`; equal positions are a hard stop where the end color
/// takes over. A degenerate line (rejected by scene validation on the
/// rasterization path) yields the end color here.
#[allow(clippy::many_single_char_names, clippy::too_many_arguments)]
#[must_use]
pub fn gradient_color(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    start: LinearColor,
    end: LinearColor,
    start_pos: f32,
    end_pos: f32,
    interpolation: ColorSpace,
    x: f32,
    y: f32,
) -> LinearColor {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = (dx * dx) + (dy * dy);
    if len_sq == 0.0 {
        return end;
    }
    let numerator = ((x - x0) * dx) + ((y - y0) * dy);
    let line_t = (numerator / len_sq).clamp(0.0, 1.0);
    let t = if end_pos > start_pos {
        ((line_t - start_pos) / (end_pos - start_pos)).clamp(0.0, 1.0)
    } else if line_t < start_pos {
        0.0
    } else {
        1.0
    };
    let encoded = interpolation == ColorSpace::Srgb;
    let premultiply = |color: LinearColor| {
        let (r, g, b) = if encoded {
            (
                srgb_encode(color.r),
                srgb_encode(color.g),
                srgb_encode(color.b),
            )
        } else {
            (color.r, color.g, color.b)
        };
        [r * color.a, g * color.a, b * color.a, color.a]
    };
    let from = premultiply(start);
    let to = premultiply(end);
    let a = from[3] + ((to[3] - from[3]) * t);
    if a == 0.0 {
        return LinearColor::TRANSPARENT;
    }
    let channel = |index: usize| {
        let premultiplied = from[index] + ((to[index] - from[index]) * t);
        let straight = premultiplied / a;
        if encoded {
            srgb_decode(straight)
        } else {
            straight
        }
    };
    LinearColor {
        r: channel(0),
        g: channel(1),
        b: channel(2),
        a,
    }
}

/// Returns whether one point is inside the flattened path under `fill_rule`.
///
/// This exact crossing/winding evaluation is mirrored by the Tier B GPU shader.
#[must_use]
pub fn sample_is_filled(x: f32, y: f32, segments: &[LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter()),
    }
}

/// [`sample_is_filled`] over references, so a filtered scanline bucket needs no
/// copy.
fn sample_is_filled_refs(x: f32, y: f32, segments: &[&LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter().copied()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter().copied()),
    }
}

fn winding_number<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> i32 {
    let mut winding = 0_i32;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        let is_left = ((x1 - x0) * (y - y0)) - ((x - x0) * (y1 - y0));
        if y0 <= y {
            if y1 > y && is_left > 0.0 {
                winding += 1;
            }
        } else if y1 <= y && is_left < 0.0 {
            winding -= 1;
        }
    }
    winding
}

fn crossing_parity<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> bool {
    let mut inside = false;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        if (y0 <= y) != (y1 <= y) {
            let x_intersection = x0 + (((y - y0) * (x1 - x0)) / (y1 - y0));
            if x_intersection > x {
                inside = !inside;
            }
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::Path;
    use crate::scene::{DisplayCommand, LayerFilter};

    #[test]
    fn blur_layer_spreads_ink_past_the_shape_edge() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            16,
            16,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(6.0, 6.0, 10.0, 10.0)?,
                    color: LinearColor::BLACK,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Blur { radius: 2.0 },
                },
            ],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let alpha = |x: u32, y: u32| -> u8 { output.pixel(x, y).map_or(0, |pixel| pixel[3]) };
        // The shape's interior stays dark, and the blur spreads alpha into the
        // pixels just outside the unblurred edge.
        // A 4x4 square under sigma 2 has a soft, partly transparent core.
        assert!(alpha(8, 8) > 50, "interior {}", alpha(8, 8));
        assert!(alpha(4, 8) > 10, "left spread {}", alpha(4, 8));
        assert!(alpha(12, 8) > 10, "right spread {}", alpha(12, 8));
        assert!(alpha(0, 0) < 10, "far corner stays clear {}", alpha(0, 0));
        Ok(())
    }

    #[test]
    fn blur_layer_rejects_a_negative_radius() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Blur { radius: -1.0 },
                },
            ],
        )?;
        assert!(CpuRasterizer::new().rasterize(&scene).is_err());
        Ok(())
    }

    #[test]
    fn repeated_image_keeps_partial_tiles_on_all_four_edges() -> Result<(), RasterError> {
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let white = [255; 4];
        let image = Image::new(2, 2, [red, green, blue, white].concat())?;
        let scene = DisplayScene::new(
            6,
            4,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.0, 6.0, 4.0)?,
                tile: Rect::new(1.0, 1.0, 3.0, 3.0)?,
                image: image.into(),
                opacity: 1.0,
                clip: None,
            }],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let first = [white, blue, white, blue, white, blue];
        let second = [green, red, green, red, green, red];
        assert_eq!(
            output.pixels.as_chunks::<4>().0,
            [first, second, first, second].concat()
        );
        Ok(())
    }

    #[test]
    fn repeated_image_samples_centers_through_clip_and_opacity() -> Result<(), RasterError> {
        let image = Image::new(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128])?;
        let scene = DisplayScene::new(
            7,
            2,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.75, 7.0, 2.0)?,
                tile: Rect::new(0.5, 0.0, 4.5, 1.0)?,
                image: image.into(),
                opacity: 0.5,
                clip: Some(Rect::new(1.5, 0.0, 5.5, 2.0)?),
            }],
        )?;
        let output = CpuRasterizer::new().rasterize(&scene)?;
        let clear = [0; 4];
        let red = [255, 0, 0, 128];
        let green = [0, 255, 0, 64];
        let second = [clear, red, green, green, red, clear, clear];
        assert_eq!(
            output.pixels.as_chunks::<4>().0,
            [[clear; 7], second].concat()
        );
        Ok(())
    }

    #[test]
    fn repeated_image_rejects_a_zero_period() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            1,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::RepeatedImage {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0)?,
                tile: Rect::new(0.0, 0.0, 1.0, 0.0)?,
                image: Image::new(1, 1, vec![255; 4])?.into(),
                opacity: 1.0,
                clip: None,
            }],
        );
        assert!(matches!(scene, Err(RasterError::Validation(_))));
        Ok(())
    }

    #[test]
    fn integer_rect_produces_exact_pixels() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(1.0, 1.0, 3.0, 3.0)?,
                color: red,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]));
        assert_eq!(image.pixel(1, 1), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel(2, 2), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 0]));
        Ok(())
    }

    /// A flat box edge snaps to the nearest pixel boundary, so the boundary
    /// pixels are fully covered instead of blended: `1.4..2.6` covers exactly
    /// pixels 1 and 2 and nothing is left half-covered.
    ///
    /// Spec: CSS Backgrounds 3 §2.4; a translucent color must paint like its
    /// pre-composited opaque equivalent, which only holds under full coverage.
    #[test]
    fn fractional_rect_snaps_its_edges_to_whole_pixels() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::WHITE,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(1.4, 1.4, 2.6, 2.6)?,
                color: LinearColor::new(1.0, 0.0, 0.0, 0.5)?,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        // 0.5 red over white in sRGB space is 255 red, 127 green and blue.
        let ink = Some([255, 127, 127, 255]);
        for (x, y) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
            assert_eq!(image.pixel(x, y), ink, "covered pixel ({x},{y})");
        }
        for (x, y) in [(0, 1), (3, 1), (1, 0), (1, 3)] {
            assert_eq!(image.pixel(x, y), Some([255, 255, 255, 255]), "({x},{y})");
        }
        Ok(())
    }

    /// A sub-pixel box must still paint: snapping widens the zero-width span to
    /// one whole pixel rather than dropping the box.
    ///
    /// Spec: CSS Backgrounds 3 §2.4 and CSS 2.2 §8.5.3 (a hairline border is
    /// painted, never discarded).
    #[test]
    fn sub_pixel_rect_still_paints_one_pixel() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(1.6, 0.0, 1.9, 4.0)?,
                    color: LinearColor::BLACK,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 2.1, 4.0, 2.2)?,
                    color: LinearColor::BLACK,
                    clip: None,
                },
            ],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        // Both spans round onto a single row/column and cover it fully.
        assert_eq!(image.pixel(2, 0), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(2, 3), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(0, 2), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(3, 2), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(2, 2), Some([0, 0, 0, 255]));
        // And they do not smear over their neighbours.
        assert_eq!(image.pixel(1, 0), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(3, 0), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(0, 1), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(3, 1), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(0, 3), Some([255, 255, 255, 255]));
        Ok(())
    }

    /// Snapping is per box, so two abutting boxes that share a fractional edge
    /// agree on it: no seam of the backdrop shows between them and neither box
    /// bleeds into the other.
    #[test]
    fn abutting_fractional_rects_share_one_snapped_edge() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            6,
            1,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 2.7, 1.0)?,
                    color: LinearColor::new(1.0, 0.0, 0.0, 0.5)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(2.7, 0.0, 6.0, 1.0)?,
                    color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                    clip: None,
                },
            ],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(image.pixel(2, 0), Some([255, 127, 127, 255]));
        assert_eq!(image.pixel(3, 0), Some([127, 127, 255, 255]));
        assert_ne!(image.pixel(2, 0), Some([255, 255, 255, 255]));
        Ok(())
    }

    #[test]
    fn overlapping_opacity_group_stays_uniform() -> Result<(), RasterError> {
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let left = Rect::new(0.0, 0.0, 10.0, 10.0)?;
        let right = Rect::new(5.0, 0.0, 15.0, 10.0)?;
        let grouped = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: left,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: right,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 0.5,
                    filter: LayerFilter::None,
                },
            ],
        )?;
        let single = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![DisplayCommand::SolidRect {
                rect: left,
                color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                clip: None,
            }],
        )?;
        let grouped = CpuRasterizer::new().rasterize(&grouped)?;
        let single = CpuRasterizer::new().rasterize(&single)?;
        let sample = single.pixel(2, 2);
        assert_eq!(grouped.pixel(2, 2), sample);
        assert_eq!(grouped.pixel(7, 2), sample);
        assert_eq!(grouped.pixel(12, 2), sample);

        let per_item = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: left,
                    color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: right,
                    color: LinearColor::new(0.0, 0.0, 1.0, 0.5)?,
                    clip: None,
                },
            ],
        )?;
        let per_item = CpuRasterizer::new().rasterize(&per_item)?;
        assert_ne!(grouped.pixel(7, 2), per_item.pixel(7, 2));
        Ok(())
    }

    #[test]
    fn invert_of_opaque_yellow_is_blue() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 4.0, 4.0)?,
                    color: LinearColor::new(1.0, 1.0, 0.0, 1.0)?,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: LayerFilter::Invert { amount: 1.0 },
                },
            ],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(image.pixel(1, 1), Some([0, 0, 255, 255]));
        Ok(())
    }

    #[test]
    fn a_layer_must_be_closed() {
        let opened = DisplayScene::new(1, 1, LinearColor::WHITE, vec![DisplayCommand::BeginLayer]);
        assert!(opened.is_err());
    }

    #[test]
    fn triangle_path_is_antialiased_deterministically() -> Result<(), RasterError> {
        let mut builder = Path::builder();
        builder.move_to(1.0, 1.0)?;
        builder.line_to(7.0, 1.0)?;
        builder.line_to(4.0, 7.0)?;
        builder.close();
        let scene = DisplayScene::new(
            8,
            8,
            LinearColor::WHITE,
            vec![DisplayCommand::FillPath {
                path: builder.finish(),
                fill_rule: FillRule::NonZero,
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let first = CpuRasterizer::new().rasterize(&scene)?;
        let second = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(first, second);
        assert!(first.pixels.iter().any(|v| *v != 0 && *v != 255));
        Ok(())
    }

    #[test]
    fn glyph_run_composites_its_mask_at_the_pen_origin() -> Result<(), RasterError> {
        let mask = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 1,
            top: 1,
            width: 2,
            height: 2,
            coverage: vec![255; 4],
        });
        let scene = DisplayScene::new(
            8,
            8,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![GlyphPlacement {
                    mask,
                    x: 2.0,
                    y: 2.0,
                }],
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        // Origin (2,2) plus the mask's (1,1) offset puts ink on (3,3)..(4,4).
        assert_eq!(image.pixel(3, 3), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(4, 4), Some([0, 0, 0, 255]));
        assert_eq!(image.pixel(2, 2), Some([255, 255, 255, 255]));
        assert_eq!(image.pixel(5, 3), Some([255, 255, 255, 255]));
        Ok(())
    }

    /// Overlapping masks of one translucent run blend the group opacity once.
    ///
    /// Spec: CSS Color 3 §3.2. Two fully covered pixels of black at alpha 0.5
    /// over white must match a single glyph. Source-over of the color twice
    /// would darken the overlap (0.5 over 0.5 is 0.75).
    #[test]
    fn overlapping_translucent_glyphs_blend_as_one_group() -> Result<(), RasterError> {
        let color = LinearColor::new(0.0, 0.0, 0.0, 0.5)?;
        let wide = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 0,
            top: 0,
            width: 2,
            height: 1,
            coverage: vec![255, 255],
        });
        let overlap = std::sync::Arc::new(crate::glyph::GlyphMask {
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            coverage: vec![255],
        });
        let once = DisplayScene::new(
            3,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![GlyphPlacement {
                    mask: wide.clone(),
                    x: 0.0,
                    y: 0.0,
                }],
                color,
                clip: None,
            }],
        )?;
        let twice = DisplayScene::new(
            3,
            1,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: vec![
                    GlyphPlacement {
                        mask: wide,
                        x: 0.0,
                        y: 0.0,
                    },
                    GlyphPlacement {
                        mask: overlap,
                        x: 0.0,
                        y: 0.0,
                    },
                ],
                color,
                clip: None,
            }],
        )?;
        let single = CpuRasterizer::new().rasterize(&once)?;
        let grouped = CpuRasterizer::new().rasterize(&twice)?;
        let ink = single.pixel(0, 0);
        assert_eq!(grouped.pixel(0, 0), ink);
        assert_eq!(grouped.pixel(1, 0), single.pixel(1, 0));
        assert_eq!(grouped.pixel(2, 0), Some([255, 255, 255, 255]));
        assert_ne!(ink, Some([0, 0, 0, 255]));
        assert_ne!(ink, Some([255, 255, 255, 255]));
        Ok(())
    }

    #[test]
    fn gradient_encoded_srgb_midpoint_matches_legacy_interpolation() -> Result<(), RasterError> {
        // CSS Color 4: legacy colors interpolate in gamma-encoded sRGB, so the
        // red-to-green midpoint is (128, 128, 0), not the linear-light value.
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            red,
            green,
            0.0,
            1.0,
            ColorSpace::Srgb,
            50.0,
            0.0,
        );
        let [r, g, b, a] = mid.to_rgba8_srgb();
        assert!((127..=128).contains(&r), "red channel {r}");
        assert!((127..=128).contains(&g), "green channel {g}");
        assert_eq!([b, a], [0, 255]);
        Ok(())
    }

    #[test]
    fn gradient_linear_midpoint_matches_srgb_linear_interpolation() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let green = LinearColor::new(0.0, 1.0, 0.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            red,
            green,
            0.0,
            1.0,
            ColorSpace::LinearSrgb,
            50.0,
            0.0,
        );
        let [r, g, b, a] = mid.to_rgba8_srgb();
        assert!((186..=189).contains(&r), "red channel {r}");
        assert!((186..=189).contains(&g), "green channel {g}");
        assert_eq!([b, a], [0, 255]);
        Ok(())
    }

    #[test]
    fn gradient_interpolates_premultiplied_alpha() -> Result<(), RasterError> {
        // Transparent red contributes no red at the midpoint (CSS Color 4
        // premultiplied interpolation); a straight-alpha lerp would.
        let clear_red = LinearColor::new(1.0, 0.0, 0.0, 0.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let mid = gradient_color(
            0.0,
            0.0,
            100.0,
            0.0,
            clear_red,
            blue,
            0.0,
            1.0,
            ColorSpace::LinearSrgb,
            50.0,
            0.0,
        );
        assert_eq!(mid.r, 0.0);
        assert_eq!(mid.g, 0.0);
        assert_eq!(mid.b, 1.0);
        assert_eq!(mid.a, 0.5);
        Ok(())
    }

    #[test]
    fn gradient_stop_positions_offset_clamp_and_hard_stop() {
        let black = LinearColor::BLACK;
        let white = LinearColor::WHITE;
        let at = |x: f32, start_pos: f32, end_pos: f32| {
            gradient_color(
                0.0,
                0.0,
                100.0,
                0.0,
                black,
                white,
                start_pos,
                end_pos,
                ColorSpace::LinearSrgb,
                x,
                0.0,
            )
        };
        // Offset stops: solid before 25%, solid after 75%, midpoint at 50%.
        assert_eq!(at(0.0, 0.25, 0.75), black);
        assert_eq!(at(100.0, 0.25, 0.75), white);
        let mid = at(50.0, 0.25, 0.75);
        assert!((mid.r - 0.5).abs() < 1e-6, "{}", mid.r);
        // Hard stop: black before the shared position, white at and after it.
        assert_eq!(at(25.0, 0.5, 0.5), black);
        assert_eq!(at(50.0, 0.5, 0.5), white);
        assert_eq!(at(75.0, 0.5, 0.5), white);
    }

    #[test]
    fn glyph_run_with_no_glyphs_paints_nothing() -> Result<(), RasterError> {
        let scene = DisplayScene::new(
            4,
            4,
            LinearColor::WHITE,
            vec![DisplayCommand::GlyphRun {
                glyphs: Vec::new(),
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let image = CpuRasterizer::new().rasterize(&scene)?;
        assert!(
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [255, 255, 255, 255])
        );
        Ok(())
    }

    #[test]
    fn fill_gradient_supports_multi_stop_radial_conic_repeating_and_oklab()
    -> Result<(), RasterError> {
        let mut rect_builder = Path::builder();
        rect_builder.move_to(0.0, 0.0)?;
        rect_builder.line_to(40.0, 0.0)?;
        rect_builder.line_to(40.0, 10.0)?;
        rect_builder.line_to(0.0, 10.0)?;
        rect_builder.close();
        let rect_path = rect_builder.finish();

        let mut square_builder = Path::builder();
        square_builder.move_to(0.0, 0.0)?;
        square_builder.line_to(20.0, 0.0)?;
        square_builder.line_to(20.0, 20.0)?;
        square_builder.line_to(0.0, 20.0)?;
        square_builder.close();
        let square_path = square_builder.finish();

        let stops = vec![
            crate::scene::GradientStop {
                offset: 0.0,
                color: LinearColor::new(1.0, 0.0, 0.0, 1.0)?,
            },
            crate::scene::GradientStop {
                offset: 0.5,
                color: LinearColor::new(0.0, 1.0, 0.0, 1.0)?,
            },
            crate::scene::GradientStop {
                offset: 1.0,
                color: LinearColor::new(0.0, 0.0, 1.0, 1.0)?,
            },
        ];
        let scene = DisplayScene::new(
            40,
            10,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: rect_path,
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Linear {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 40.0,
                    y1: 0.0,
                },
                stops: stops.clone(),
                repeating: false,
                space: crate::scene::GradientSpace::Srgb,
                clip: None,
            }],
        )?;
        let linear_img = CpuRasterizer::new().rasterize(&scene)?;
        let px_at = |img: &Image, x: u32, y: u32| -> [u8; 4] { img.pixel(x, y).unwrap_or([0; 4]) };
        assert!(px_at(&linear_img, 1, 5)[0] > 230);
        assert!(px_at(&linear_img, 20, 5)[1] > 230);
        assert!(px_at(&linear_img, 38, 5)[2] > 230);

        let radial_scene = DisplayScene::new(
            20,
            20,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: square_path.clone(),
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Radial {
                    cx: 10.0,
                    cy: 10.0,
                    rx: 10.0,
                    ry: 10.0,
                },
                stops: stops.clone(),
                repeating: true,
                space: crate::scene::GradientSpace::Oklab,
                clip: None,
            }],
        )?;
        let radial_img = CpuRasterizer::new().rasterize(&radial_scene)?;
        assert!(px_at(&radial_img, 10, 10)[0] > 220);

        let conic_scene = DisplayScene::new(
            20,
            20,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillGradient {
                path: square_path,
                fill_rule: FillRule::NonZero,
                kind: crate::scene::GradientKind::Conic {
                    cx: 10.0,
                    cy: 10.0,
                    angle_rad: 0.0,
                },
                stops,
                repeating: false,
                space: crate::scene::GradientSpace::LinearSrgb,
                clip: None,
            }],
        )?;
        let conic_img = CpuRasterizer::new().rasterize(&conic_scene)?;
        assert_eq!(conic_img.pixels.len(), 20 * 20 * 4);
        Ok(())
    }

    #[test]
    fn backdrop_filter_and_clip_layer_mask_rasterize_cleanly() -> Result<(), RasterError> {
        let mut clip_builder = Path::builder();
        clip_builder.move_to(10.0, 0.0)?;
        clip_builder.line_to(20.0, 10.0)?;
        clip_builder.line_to(10.0, 20.0)?;
        clip_builder.line_to(0.0, 10.0)?;
        clip_builder.close();
        let clip_path = clip_builder.finish();

        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let scene = DisplayScene::new(
            20,
            20,
            LinearColor::WHITE,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(8.0, 0.0, 12.0, 20.0)?,
                    color: red,
                    clip: None,
                },
                DisplayCommand::BackdropFilter {
                    rect: Rect::new(4.0, 4.0, 16.0, 16.0)?,
                    mask: None,
                    filters: vec![crate::scene::LayerFilter::Blur { radius: 2.0 }],
                    clip: None,
                },
                DisplayCommand::BeginClipLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 20.0, 20.0)?,
                    color: blue,
                    clip: None,
                },
                DisplayCommand::EndClipLayer {
                    path: clip_path,
                    fill_rule: FillRule::NonZero,
                    clip: None,
                },
            ],
        )?;
        let img = CpuRasterizer::new().rasterize(&scene)?;
        assert_eq!(img.pixel(0, 0), Some([255, 255, 255, 255]));
        assert_eq!(img.pixel(10, 10), Some([0, 0, 255, 255]));
        Ok(())
    }

    #[test]
    fn tight_offscreen_blur_and_nested_clip_preserve_full_spread() -> Result<(), RasterError> {
        let mut clip_builder = Path::builder();
        clip_builder.move_to(14.0, 14.0)?;
        clip_builder.line_to(18.0, 14.0)?;
        clip_builder.line_to(18.0, 18.0)?;
        clip_builder.line_to(14.0, 18.0)?;
        clip_builder.close();
        let clip_path = clip_builder.finish();

        // A solid bar outside `[14, 18)` blurs inward into `[14, 18)` before the
        // outer ClipLayer trims `[14, 18)`. Tight bounds must keep the inner blur
        // layer unclipped by the outer ClipLayer until EndLayer composites.
        let scene = DisplayScene::new(
            32,
            32,
            LinearColor::WHITE,
            vec![
                DisplayCommand::BeginClipLayer,
                DisplayCommand::BeginLayer,
                DisplayCommand::SolidRect {
                    rect: Rect::new(10.0, 14.0, 13.0, 18.0)?,
                    color: LinearColor::BLACK,
                    clip: None,
                },
                DisplayCommand::EndLayer {
                    opacity: 1.0,
                    filter: crate::scene::LayerFilter::Blur { radius: 2.0 },
                },
                DisplayCommand::EndClipLayer {
                    path: clip_path,
                    fill_rule: FillRule::NonZero,
                    clip: None,
                },
            ],
        )?;
        let img = CpuRasterizer::new().rasterize(&scene)?;
        // Left edge inside clip receives blurred black halo from [10, 13); far outside stays white.
        let inner = img
            .pixel(14, 15)
            .ok_or_else(|| RasterError::Validation("inner pixel out of bounds".into()))?;
        let outside = img
            .pixel(12, 15)
            .ok_or_else(|| RasterError::Validation("outside pixel out of bounds".into()))?;
        assert!(
            inner[0] < 255,
            "blur spread should enter clip region: {inner:?}"
        );
        assert_eq!(outside, [255, 255, 255, 255]);

        let bounds = compute_layer_bounds(&scene.commands, 32, 32)?;
        assert!(bounds[0].is_some());
        assert!(bounds[1].is_some());
        Ok(())
    }

    #[test]
    fn scanline_gap_path_coverage_matches_brute_force_subpixels() -> Result<(), RasterError> {
        // Concave star + inner hole tested under both NonZero and EvenOdd with
        // fractional clip boundaries to prove scanline-gap fill is bit-exact.
        let mut pb = Path::builder();
        pb.move_to(2.25, 2.5)?;
        pb.line_to(29.75, 4.0)?;
        pb.line_to(20.0, 15.0)?;
        pb.line_to(28.5, 27.5)?;
        pb.line_to(3.5, 25.0)?;
        pb.line_to(11.5, 14.5)?;
        pb.close();
        pb.move_to(13.0, 10.0)?;
        pb.line_to(19.5, 10.0)?;
        pb.line_to(19.5, 20.5)?;
        pb.line_to(13.0, 20.5)?;
        pb.close();
        let path = pb.finish();
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        let seg_refs: Vec<&LineSegment> = segments.iter().collect();
        let sample_count = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
        let inv_samples = 1.0 / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
        let inv_sample_count = 1.0 / exact_u32_to_f32(sample_count);

        for fill_rule in [FillRule::NonZero, FillRule::EvenOdd] {
            for clip in [None, Some(Rect::new(5.375, 4.125, 25.625, 24.875)?)] {
                let mut fast = vec![0.0_f32; 32 * 32];
                visit_path_coverage(&segments, fill_rule, clip, 32, 32, None, |x, y, cov| {
                    fast[(y as usize) * 32 + (x as usize)] = cov;
                    Ok(())
                })?;
                for y in 0..32_u32 {
                    for x in 0..32_u32 {
                        let mut covered = 0_u32;
                        for sy in 0..REFERENCE_SAMPLES_PER_AXIS {
                            let py =
                                exact_u32_to_f32(y) + (exact_u32_to_f32(sy) + 0.5) * inv_samples;
                            for sx in 0..REFERENCE_SAMPLES_PER_AXIS {
                                let px = exact_u32_to_f32(x)
                                    + (exact_u32_to_f32(sx) + 0.5) * inv_samples;
                                let in_clip = clip.is_none_or(|c| {
                                    px >= c.x0 && px < c.x1 && py >= c.y0 && py < c.y1
                                });
                                if in_clip && sample_is_filled_refs(px, py, &seg_refs, fill_rule) {
                                    covered += 1;
                                }
                            }
                        }
                        let want = exact_u32_to_f32(covered) * inv_sample_count;
                        let got = fast[(y as usize) * 32 + (x as usize)];
                        assert_eq!(
                            got.to_bits(),
                            want.to_bits(),
                            "mismatch at ({x},{y}) rule={fill_rule:?} clip={clip:?}: got={got} want={want}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn srgb_blender_matches_reference_composite_bit_identically() {
        let mut blender = SrgbBlender::new();
        let samples = [
            PremulLinearColor::from_straight(LinearColor::TRANSPARENT),
            PremulLinearColor::from_straight(LinearColor {
                r: 0.012,
                g: 0.076,
                b: 0.686,
                a: 0.68,
            }),
            PremulLinearColor::from_straight(LinearColor {
                r: 0.003,
                g: 0.004,
                b: 0.006,
                a: 1.0,
            }),
            PremulLinearColor::from_straight(LinearColor {
                r: 0.9,
                g: 0.35,
                b: 0.12,
                a: 0.35,
            }),
        ];
        // Exercise both cold misses, repeated dst hits, and repeated (src, dst) hits.
        for &dst in &samples {
            for &src in &samples {
                for _ in 0..2 {
                    let got = blender.blend(src, dst);
                    let want = composite_srgb(src, dst);
                    assert_eq!(got.r.to_bits(), want.r.to_bits());
                    assert_eq!(got.g.to_bits(), want.g.to_bits());
                    assert_eq!(got.b.to_bits(), want.b.to_bits());
                    assert_eq!(got.a.to_bits(), want.a.to_bits());
                }
            }
        }
    }

    #[test]
    fn srgb_sprite_composite_matches_full_layer_rasterization() -> Result<(), RasterError> {
        let bg_color = LinearColor::new(0.02, 0.04, 0.08, 1.0)?;
        let bg_stripe = LinearColor::new(0.65, 0.12, 0.28, 1.0)?;
        let shadow_color = LinearColor::new(0.012, 0.076, 0.686, 0.35)?;
        let pill_color = LinearColor::new(0.012, 0.076, 0.686, 1.0)?;
        let bg_scene = DisplayScene::new(
            48,
            32,
            bg_color,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 12.0, 48.0, 22.0)?,
                color: bg_stripe,
                clip: None,
            }],
        )?;
        let sprite_cmds = vec![
            DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 0.0, 16.0, 10.0)?,
                color: shadow_color,
                clip: None,
            },
            DisplayCommand::SolidRect {
                rect: Rect::new(2.0, 2.0, 14.0, 8.0)?,
                color: pill_color,
                clip: None,
            },
        ];
        let sprite_scene =
            DisplayScene::new(16, 10, LinearColor::TRANSPARENT, sprite_cmds.clone())?;
        let raster = CpuRasterizer::new();
        let bg_surface = raster.rasterize_sprite_surface(&bg_scene)?;
        let sprite_surface = raster.rasterize_sprite_surface(&sprite_scene)?;

        for &(dx, dy, opacity) in &[(6_u32, 8_u32, 0.65_f32), (14, 10, 1.0), (20, 4, 0.25)] {
            let mut dst = raster.rasterize(&bg_scene)?;
            composite_srgb_sprite_over_bg(
                &mut dst,
                &bg_surface,
                None,
                (0, 0),
                &sprite_surface,
                (exact_u32_to_f32(dx), exact_u32_to_f32(dy)),
                opacity,
                (0, 0, 48, 32),
            );
            let shifted_sprite = vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(
                        exact_u32_to_f32(dx),
                        exact_u32_to_f32(dy),
                        exact_u32_to_f32(dx + 16),
                        exact_u32_to_f32(dy + 10),
                    )?,
                    color: shadow_color,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(
                        exact_u32_to_f32(dx + 2),
                        exact_u32_to_f32(dy + 2),
                        exact_u32_to_f32(dx + 14),
                        exact_u32_to_f32(dy + 8),
                    )?,
                    color: pill_color,
                    clip: None,
                },
            ];
            let mut full_cmds = bg_scene.commands.clone();
            full_cmds.push(DisplayCommand::BeginLayer);
            full_cmds.extend(shifted_sprite);
            full_cmds.push(DisplayCommand::EndLayer {
                opacity,
                filter: crate::scene::LayerFilter::None,
            });
            let want = raster.rasterize(&DisplayScene::new(48, 32, bg_color, full_cmds)?)?;
            assert_eq!(
                dst, want,
                "integer sprite composite mismatch at dx={dx} dy={dy} opacity={opacity}"
            );
        }

        // Crop preserves exact sub-surface bytes and sRGB floats.
        let cropped = bg_surface.crop(4, 10, 20, 12)?;
        assert_eq!(cropped.width, 20);
        assert_eq!(cropped.height, 12);
        assert_eq!(cropped.srgb[2 * 20], bg_surface.srgb[12 * 48 + 4]);
        Ok(())
    }

    #[test]
    fn srgb_roundtrip_thresholds_match_lut_decode_quantize_bit_identically() {
        let dec_lut = crate::color::srgb_decode_lut();
        let tables = crate::color::srgb_quantize_tables();
        let thresholds = srgb_roundtrip_thresholds();

        for &t in thresholds {
            let bits = t.to_bits();
            for candidate_bits in [bits.saturating_sub(1), bits, bits.saturating_add(1)] {
                let v = f32::from_bits(candidate_bits);
                let got = quantize_srgb_roundtrip(v, thresholds);
                let want = crate::color::quantize_srgb_u8_with_tables(
                    crate::color::srgb_decode_with_lut(v, dec_lut),
                    tables,
                );
                assert_eq!(
                    got, want,
                    "threshold mismatch at v={v} (bits={candidate_bits:#x})"
                );
            }
        }
        for i in 0..=10_000_u32 {
            let v = exact_u32_to_f32(i) / 10_000.0;
            let got = quantize_srgb_roundtrip(v, thresholds);
            let want = crate::color::quantize_srgb_u8_with_tables(
                crate::color::srgb_decode_with_lut(v, dec_lut),
                tables,
            );
            assert_eq!(got, want, "sweep mismatch at v={v}");
        }
    }

    #[test]
    fn axis_aligned_fractional_sprite_paths_match_general_bilinear() -> Result<(), RasterError> {
        let bg_color = LinearColor::new(0.02, 0.04, 0.08, 1.0)?;
        let bg_scene = DisplayScene::new(
            48,
            36,
            bg_color,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(0.0, 10.0, 48.0, 24.0)?,
                color: LinearColor::new(0.55, 0.14, 0.25, 1.0)?,
                clip: None,
            }],
        )?;
        let fg_scene = DisplayScene::new(
            48,
            36,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(20.0, 12.0, 32.0, 26.0)?,
                    color: LinearColor::new(0.9, 0.25, 0.1, 0.45)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(32.0, 12.0, 40.0, 26.0)?,
                    color: LinearColor::new(0.1, 0.8, 0.3, 1.0)?,
                    clip: None,
                },
            ],
        )?;
        let sprite_scene = DisplayScene::new(
            18,
            12,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(0.0, 0.0, 18.0, 12.0)?,
                    color: LinearColor::new(0.012, 0.076, 0.686, 0.35)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(3.0, 2.0, 15.0, 10.0)?,
                    color: LinearColor::new(0.012, 0.076, 0.686, 1.0)?,
                    clip: None,
                },
            ],
        )?;
        let raster = CpuRasterizer::new();
        let bg = raster.rasterize_sprite_surface(&bg_scene)?;
        let fg = raster.rasterize_sprite_surface(&fg_scene)?;
        let sprite = raster.rasterize_sprite_surface(&sprite_scene)?;

        let cases = [
            (8.0_f32, 6.36_f32, 0.72_f32),
            (16.0, 10.75, 1.0),
            (7.35, 8.0, 0.68),
            (18.6, 12.0, 1.0),
            (-2.0, 4.25, 0.8),
            (-2.4, 4.0, 0.8),
        ];
        for with_fg in [false, true] {
            let fg_opt = with_fg.then_some(&fg);
            for &(sx, sy, opacity) in &cases {
                let mut got = raster.rasterize(&bg_scene)?;
                composite_srgb_sprite_over_bg(
                    &mut got,
                    &bg,
                    fg_opt,
                    (0, 0),
                    &sprite,
                    (sx, sy),
                    opacity,
                    (0, 0, 48, 36),
                );
                let mut ref_img = raster.rasterize(&bg_scene)?;
                restore_bg_and_fg_rect(
                    &mut ref_img,
                    &bg,
                    fg_opt,
                    (0, 0),
                    (0, 0, 48, 36),
                    srgb_roundtrip_thresholds(),
                );
                composite_sprite_bilinear(
                    &mut ref_img,
                    &bg,
                    fg_opt,
                    (0, 0),
                    &sprite,
                    (sx, sy),
                    opacity,
                    (0, 0, 48, 36),
                );
                for (idx, (&a, &b)) in got.pixels.iter().zip(ref_img.pixels.iter()).enumerate() {
                    assert!(
                        a.abs_diff(b) <= 1,
                        "mismatch >1 LSB at byte {idx} for with_fg={with_fg} origin=({sx},{sy}) opacity={opacity}: got={a} want={b}"
                    );
                }
            }
        }
        Ok(())
    }
}
