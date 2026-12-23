//! SVG filter graph evaluation over rasterized path groups.
//!
//! Spec: Filter Effects Module Level 1 §§8–10 and SVG 2 §14. A filtered
//! element's draws are rasterized into the filter region through the ordinary
//! display-command rasterizer, the primitive graph runs over that buffer, and
//! the result is emitted as one image display item, so filtered content works
//! in every tiled CPU raster path.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use ae_css::Rgba;
use ae_css::color::{linear_to_srgb, srgb_to_linear};
use ae_layout::{
    SvgBlendMode, SvgCompositeOp, SvgDraw, SvgFilterGraph, SvgFilterInput, SvgFilterKind,
    SvgFilterPrimitive, SvgLightSource, SvgPathDraw, SvgTransferFn,
};
use ae_raster::scene::{Image, pixel_byte_len};

use super::svg::MAX_SURFACE_PIXELS;
use super::{
    BoxRect, BuildDiagnostics, DisplayItem, DisplayItemKind, EffectNodeId, ScrollNodeId,
    TransformNodeId,
};
use crate::display::ImageTile;

/// One working buffer: straight (non-premultiplied) RGBA in the filter color
/// space, row-major over the filter region.
#[derive(Clone)]
struct Buffer {
    px: Vec<[f32; 4]>,
    /// The subregion the producing primitive was clipped to, in buffer-local
    /// pixels, used by `feTile` (Filter Effects 1 §9.17).
    tile_rect: Option<[usize; 4]>,
}

struct EvalCtx {
    width: usize,
    height: usize,
    /// Device position of the buffer's top-left pixel.
    origin: [f64; 2],
    linear: bool,
}

impl EvalCtx {
    fn blank(&self) -> Buffer {
        Buffer {
            px: vec![[0.0; 4]; self.width * self.height],
            tile_rect: None,
        }
    }
}

fn decode_channel(value: f32, linear: bool) -> f32 {
    if linear {
        #[allow(clippy::cast_possible_truncation)]
        {
            srgb_to_linear(f64::from(value)) as f32
        }
    } else {
        value
    }
}

fn encode_channel(value: f64, linear: bool) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    {
        (if linear { linear_to_srgb(value) } else { value }) as f32
    }
}

/// Converts a color from sRGB into the filter color space.
fn convert_color(color: Rgba, linear: bool) -> [f32; 4] {
    [
        decode_channel(color.r, linear),
        decode_channel(color.g, linear),
        decode_channel(color.b, linear),
        color.a,
    ]
}

/// Rasterizes `draws` into a `width`x`height` buffer whose top-left pixel sits
/// at device `origin`, reusing the shared display-command rasterizer.
fn rasterize_group(
    draws: &[&SvgPathDraw],
    width: u32,
    height: u32,
    origin: [f64; 2],
) -> Option<Image> {
    let translated: Vec<SvgDraw> = draws
        .iter()
        .map(|draw| {
            let mut copy = (*draw).clone();
            copy.transform[4] -= origin[0];
            copy.transform[5] -= origin[1];
            copy.filter = None;
            if let Some(mask) = copy.mask.take() {
                let shifted: Vec<SvgPathDraw> = mask
                    .iter()
                    .map(|m| {
                        let mut m = m.clone();
                        m.transform[4] -= origin[0];
                        m.transform[5] -= origin[1];
                        m
                    })
                    .collect();
                copy.mask = Some(Arc::from(shifted));
            }
            SvgDraw::Path(Box::new(copy))
        })
        .collect();
    super::svg::rasterize_svg_draws(width, height, &translated)
}

/// Evaluates `graph` over `draws` and emits the filtered image.
///
/// Returns `true` when an item was emitted.
pub(super) fn emit_filtered_path_group(
    viewport: BoxRect,
    draws: &[&SvgPathDraw],
    graph: &SvgFilterGraph,
    slot: ae_base::NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(image) = filtered_group_image(viewport, draws, graph, diagnostics) else {
        return false;
    };
    let (left, top, image) = image;
    let rect = BoxRect {
        x0: left + viewport.x0,
        y0: top + viewport.y0,
        x1: left + viewport.x0 + f64::from(image.width),
        y1: top + viewport.y0 + f64::from(image.height),
    };
    let Some(rect) = rect.raster() else {
        return false;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(ImageTile {
            rect,
            image: Arc::new(image),
        }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    });
    true
}

/// Rasterizes and filters one group, returning `(x0, y0, image)` in viewport
/// coordinates. Standalone-image rasterization uses it with a zero offset.
pub(super) fn filtered_group_image(
    viewport: BoxRect,
    draws: &[&SvgPathDraw],
    graph: &SvgFilterGraph,
    diagnostics: &mut BuildDiagnostics,
) -> Option<(f64, f64, Image)> {
    let [rx, ry, rw, rh] = graph.region;
    let x0 = rx.floor().max(0.0);
    let y0 = ry.floor().max(0.0);
    let x1 = (rx + rw).ceil().min(viewport.width());
    let y1 = (ry + rh).ceil().min(viewport.height());
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (width, height) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let count = pixel_byte_len(width, height).ok()?;
    let total = diagnostics.svg_surface_pixels.checked_add(count / 4)?;
    if total > MAX_SURFACE_PIXELS {
        return None;
    }
    diagnostics.svg_surface_pixels = total;
    let ctx = EvalCtx {
        width: width as usize,
        height: height as usize,
        origin: [x0, y0],
        linear: graph.linear_rgb,
    };
    let source = rasterize_group(draws, width, height, [x0, y0])?;
    let mut source_graphic = ctx.blank();
    for (dst, chunk) in source_graphic
        .px
        .iter_mut()
        .zip(source.pixels.as_chunks::<4>().0)
    {
        let a = f32::from(chunk[3]) / 255.0;
        *dst = [
            decode_channel(f32::from(chunk[0]) / 255.0, ctx.linear),
            decode_channel(f32::from(chunk[1]) / 255.0, ctx.linear),
            decode_channel(f32::from(chunk[2]) / 255.0, ctx.linear),
            a,
        ];
    }
    let result = evaluate_graph(&ctx, &source_graphic, graph)?;
    let mut out = Vec::new();
    out.try_reserve_exact(count).ok()?;
    for px in &result.px {
        let color = Rgba::new(
            encode_channel(f64::from(px[0]), ctx.linear),
            encode_channel(f64::from(px[1]), ctx.linear),
            encode_channel(f64::from(px[2]), ctx.linear),
            px[3],
        );
        out.extend_from_slice(&color.to_u8_rgba());
    }
    Some((x0, y0, Image::new(width, height, out).ok()?))
}

fn source_alpha(source: &Buffer) -> Buffer {
    Buffer {
        px: source.px.iter().map(|p| [0.0, 0.0, 0.0, p[3]]).collect(),
        tile_rect: source.tile_rect,
    }
}

fn evaluate_graph(ctx: &EvalCtx, source: &Buffer, graph: &SvgFilterGraph) -> Option<Buffer> {
    let mut named: HashMap<&str, Buffer> = HashMap::new();
    let mut previous: Option<Buffer> = None;
    if graph.primitives.is_empty() {
        // Spec: Filter Effects 1 §5 — a filter with no primitives has no
        // filter primitive tree, so the element renders nothing.
        return Some(ctx.blank());
    }
    for primitive in &graph.primitives {
        let mut result = apply_primitive(ctx, source, primitive, previous.as_ref(), &named)?;
        if let Some(sub) = primitive.subregion {
            let local = clip_rect_to_buffer(ctx, sub);
            clip_buffer(ctx, &mut result, local);
            result.tile_rect = Some(local);
        }
        if let Some(name) = &primitive.result {
            named.insert(name.as_str(), result.clone());
        }
        previous = Some(result);
    }
    previous
}

fn clip_rect_to_buffer(ctx: &EvalCtx, sub: [f64; 4]) -> [usize; 4] {
    let x0 = (sub[0] - ctx.origin[0]).floor().max(0.0);
    let y0 = (sub[1] - ctx.origin[1]).floor().max(0.0);
    #[allow(clippy::cast_precision_loss)]
    let x1 = (sub[0] + sub[2] - ctx.origin[0])
        .ceil()
        .min(ctx.width as f64);
    #[allow(clippy::cast_precision_loss)]
    let y1 = (sub[1] + sub[3] - ctx.origin[1])
        .ceil()
        .min(ctx.height as f64);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        [
            x0 as usize,
            y0 as usize,
            (x1.max(x0)) as usize,
            (y1.max(y0)) as usize,
        ]
    }
}

fn clip_buffer(ctx: &EvalCtx, buffer: &mut Buffer, rect: [usize; 4]) {
    for y in 0..ctx.height {
        for x in 0..ctx.width {
            if x < rect[0] || x >= rect[2] || y < rect[1] || y >= rect[3] {
                buffer.px[y * ctx.width + x] = [0.0; 4];
            }
        }
    }
}

fn resolve_input<'a>(
    source: &'a Buffer,
    input: &SvgFilterInput,
    previous: Option<&'a Buffer>,
    named: &'a HashMap<&str, Buffer>,
) -> Option<Buffer> {
    match input {
        SvgFilterInput::Auto => Some(previous.unwrap_or(source).clone()),
        SvgFilterInput::SourceGraphic => Some(source.clone()),
        SvgFilterInput::SourceAlpha => Some(source_alpha(source)),
        SvgFilterInput::Named(name) => named.get(name.as_str()).cloned(),
    }
}

#[allow(clippy::too_many_lines)]
fn apply_primitive(
    ctx: &EvalCtx,
    source: &Buffer,
    primitive: &SvgFilterPrimitive,
    previous: Option<&Buffer>,
    named: &HashMap<&str, Buffer>,
) -> Option<Buffer> {
    let input = || resolve_input(source, &primitive.input, previous, named);
    let input2 = || resolve_input(source, &primitive.input2, previous, named);
    Some(match &primitive.kind {
        SvgFilterKind::Flood { color } => {
            let fill = convert_color(*color, ctx.linear);
            Buffer {
                px: vec![fill; ctx.width * ctx.height],
                tile_rect: None,
            }
        }
        SvgFilterKind::GaussianBlur { std_x, std_y } => {
            let mut buf = input()?;
            gaussian_blur(ctx, &mut buf, *std_x, *std_y);
            buf
        }
        SvgFilterKind::Offset { dx, dy } => offset(ctx, &input()?, *dx, *dy),
        SvgFilterKind::Merge { inputs } => {
            let mut acc = ctx.blank();
            for item in inputs {
                let layer = resolve_input(source, item, previous, named)?;
                composite_over(&mut acc, &layer);
            }
            acc
        }
        SvgFilterKind::Composite { op, k } => {
            let a = input()?;
            let b = input2()?;
            composite(&a, &b, *op, *k)
        }
        SvgFilterKind::ColorMatrix { matrix } => color_matrix(&input()?, matrix),
        SvgFilterKind::Blend { mode } => {
            let a = input()?;
            let b = input2()?;
            blend(&a, &b, *mode)
        }
        SvgFilterKind::DropShadow {
            dx,
            dy,
            std_x,
            std_y,
            color,
        } => {
            let src = input()?;
            let mut shadow = source_alpha(&src);
            gaussian_blur(ctx, &mut shadow, *std_x, *std_y);
            let tint = convert_color(*color, ctx.linear);
            for px in &mut shadow.px {
                *px = [tint[0], tint[1], tint[2], px[3] * tint[3]];
            }
            let mut out = offset(ctx, &shadow, *dx, *dy);
            composite_over(&mut out, &src);
            out
        }
        SvgFilterKind::Tile => tile(ctx, &input()?),
        SvgFilterKind::ComponentTransfer { functions } => {
            let mut buf = input()?;
            for px in &mut buf.px {
                for (channel, func) in px.iter_mut().zip(functions.iter()) {
                    *channel = transfer(*channel, func);
                }
            }
            buf
        }
        SvgFilterKind::Morphology {
            dilate,
            radius_x,
            radius_y,
        } => morphology(ctx, &input()?, *dilate, *radius_x, *radius_y),
        SvgFilterKind::DiffuseLighting {
            surface_scale,
            diffuse_constant,
            color,
            light,
        } => lighting(
            ctx,
            &input()?,
            *surface_scale,
            &LightModel::Diffuse {
                constant: *diffuse_constant,
            },
            *color,
            light,
        ),
        SvgFilterKind::SpecularLighting {
            surface_scale,
            specular_constant,
            specular_exponent,
            color,
            light,
        } => lighting(
            ctx,
            &input()?,
            *surface_scale,
            &LightModel::Specular {
                constant: *specular_constant,
                exponent: *specular_exponent,
            },
            *color,
            light,
        ),
        SvgFilterKind::Turbulence {
            base_frequency,
            octaves,
            seed,
            fractal_noise,
        } => turbulence(ctx, *base_frequency, *octaves, *seed, *fractal_noise),
        SvgFilterKind::DisplacementMap {
            scale,
            x_channel,
            y_channel,
        } => {
            let a = input()?;
            let b = input2()?;
            displacement(ctx, &a, &b, *scale, *x_channel, *y_channel)
        }
        SvgFilterKind::ConvolveMatrix {
            order_x,
            order_y,
            kernel,
            divisor,
            bias,
            preserve_alpha,
        } => convolve(
            ctx,
            &input()?,
            *order_x,
            *order_y,
            kernel,
            *divisor,
            *bias,
            *preserve_alpha,
        ),
    })
}

fn premultiply(px: [f32; 4]) -> [f32; 4] {
    [px[0] * px[3], px[1] * px[3], px[2] * px[3], px[3]]
}

fn unpremultiply(px: [f32; 4]) -> [f32; 4] {
    if px[3] <= 0.0 {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        [px[0] / px[3], px[1] / px[3], px[2] / px[3], px[3]]
    }
}

/// `b` over `a`, in place (premultiplied source-over).
fn composite_over(acc: &mut Buffer, layer: &Buffer) {
    for (dst, src) in acc.px.iter_mut().zip(&layer.px) {
        let d = premultiply(*dst);
        let s = premultiply(*src);
        let out = [
            s[0] + d[0] * (1.0 - s[3]),
            s[1] + d[1] * (1.0 - s[3]),
            s[2] + d[2] * (1.0 - s[3]),
            s[3] + d[3] * (1.0 - s[3]),
        ];
        *dst = unpremultiply(out);
    }
    acc.tile_rect = None;
}

/// Spec: Filter Effects 1 §9.9 — Porter-Duff and arithmetic compositing on
/// premultiplied values (`in1` over/in/out/atop/xor `in2`).
fn composite(a: &Buffer, b: &Buffer, op: SvgCompositeOp, k: [f64; 4]) -> Buffer {
    let px =
        a.px.iter()
            .zip(&b.px)
            .map(|(&pa, &pb)| {
                let s = premultiply(pa);
                let d = premultiply(pb);
                let out = match op {
                    SvgCompositeOp::Over => blend_factors(s, d, 1.0, 1.0 - s[3]),
                    SvgCompositeOp::In => blend_factors(s, d, d[3], 0.0),
                    SvgCompositeOp::Out => blend_factors(s, d, 1.0 - d[3], 0.0),
                    SvgCompositeOp::Atop => blend_factors(s, d, d[3], 1.0 - s[3]),
                    SvgCompositeOp::Xor => blend_factors(s, d, 1.0 - d[3], 1.0 - s[3]),
                    SvgCompositeOp::Arithmetic => {
                        #[allow(clippy::cast_possible_truncation)]
                        let kf = [k[0] as f32, k[1] as f32, k[2] as f32, k[3] as f32];
                        let mut out = [0.0_f32; 4];
                        for i in 0..4 {
                            out[i] = (kf[0] * s[i] * d[i] + kf[1] * s[i] + kf[2] * d[i] + kf[3])
                                .clamp(0.0, 1.0);
                        }
                        out
                    }
                };
                unpremultiply(out)
            })
            .collect();
    Buffer {
        px,
        tile_rect: None,
    }
}

fn blend_factors(s: [f32; 4], d: [f32; 4], fa: f32, fb: f32) -> [f32; 4] {
    [
        s[0] * fa + d[0] * fb,
        s[1] * fa + d[1] * fb,
        s[2] * fa + d[2] * fb,
        (s[3] * fa + d[3] * fb).clamp(0.0, 1.0),
    ]
}

/// Spec: Filter Effects 1 §9.7 and CSS Compositing 1 §9 (separable modes).
fn blend(a: &Buffer, b: &Buffer, mode: SvgBlendMode) -> Buffer {
    let px =
        a.px.iter()
            .zip(&b.px)
            .map(|(&pa, &pb)| {
                let sa = pa[3];
                let da = pb[3];
                let out_a = (sa + da * (1.0 - sa)).clamp(0.0, 1.0);
                let mut out = [0.0_f32; 4];
                for i in 0..3 {
                    let cs = pa[i];
                    let cb = pb[i];
                    let blended = match mode {
                        SvgBlendMode::Normal => cs,
                        SvgBlendMode::Multiply => cs * cb,
                        SvgBlendMode::Screen => cs + cb - cs * cb,
                        SvgBlendMode::Darken => cs.min(cb),
                        SvgBlendMode::Lighten => cs.max(cb),
                    };
                    // W3C compositing: co = αs·(1-αb)·Cs + αs·αb·B(Cb,Cs) + (1-αs)·αb·Cb
                    let co = sa * (1.0 - da) * cs + sa * da * blended + (1.0 - sa) * da * cb;
                    out[i] = if out_a > 0.0 { co / out_a } else { 0.0 };
                }
                out[3] = out_a;
                out
            })
            .collect();
    Buffer {
        px,
        tile_rect: None,
    }
}

/// Spec: Filter Effects 1 §9.6 — applied to straight (non-premultiplied) RGBA.
fn color_matrix(input: &Buffer, m: &[f64; 20]) -> Buffer {
    #[allow(clippy::cast_possible_truncation)]
    let mf: Vec<f32> = m.iter().map(|v| *v as f32).collect();
    let px = input
        .px
        .iter()
        .map(|&p| {
            let mut out = [0.0_f32; 4];
            for (row, slot) in out.iter_mut().enumerate() {
                let o = row * 5;
                *slot = (mf[o] * p[0]
                    + mf[o + 1] * p[1]
                    + mf[o + 2] * p[2]
                    + mf[o + 3] * p[3]
                    + mf[o + 4])
                    .clamp(0.0, 1.0);
            }
            out
        })
        .collect();
    Buffer {
        px,
        tile_rect: None,
    }
}

/// Spec: Filter Effects 1 §9.8 transfer functions on one channel value.
fn transfer(c: f32, func: &SvgTransferFn) -> f32 {
    let c = c.clamp(0.0, 1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    match func {
        SvgTransferFn::Identity => c,
        SvgTransferFn::Table(values) => match values.len() {
            0 => c,
            1 => values[0] as f32,
            n => {
                let pos = f64::from(c) * (n - 1) as f64;
                let k = (pos.floor() as usize).min(n - 2);
                let frac = pos - k as f64;
                ((values[k] + (values[k + 1] - values[k]) * frac) as f32).clamp(0.0, 1.0)
            }
        },
        SvgTransferFn::Discrete(values) => match values.len() {
            0 => c,
            n => {
                let k = ((f64::from(c) * n as f64).floor() as usize).min(n - 1);
                (values[k] as f32).clamp(0.0, 1.0)
            }
        },
        SvgTransferFn::Linear { slope, intercept } => {
            ((*slope * f64::from(c) + *intercept) as f32).clamp(0.0, 1.0)
        }
        SvgTransferFn::Gamma {
            amplitude,
            exponent,
            offset,
        } => ((*amplitude * f64::from(c).powf(*exponent) + *offset) as f32).clamp(0.0, 1.0),
    }
}

#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
fn offset(ctx: &EvalCtx, input: &Buffer, dx: f64, dy: f64) -> Buffer {
    #[allow(clippy::cast_possible_truncation)]
    let (dx, dy) = (dx.round() as isize, dy.round() as isize);
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        let sy = y as isize - dy;
        if sy < 0 || sy >= ctx.height as isize {
            continue;
        }
        for x in 0..ctx.width {
            let sx = x as isize - dx;
            if sx < 0 || sx >= ctx.width as isize {
                continue;
            }
            #[allow(clippy::cast_sign_loss)]
            {
                out.px[y * ctx.width + x] = input.px[sy as usize * ctx.width + sx as usize];
            }
        }
    }
    out
}

/// Spec: Filter Effects 1 §9.14 — three box blurs approximate the Gaussian;
/// box size `d = floor(s * 3 * sqrt(2π)/4 + 0.5)`.
fn gaussian_blur(ctx: &EvalCtx, buffer: &mut Buffer, std_x: f64, std_y: f64) {
    for px in &mut buffer.px {
        *px = premultiply(*px);
    }
    blur_axis(ctx, buffer, std_x, true);
    blur_axis(ctx, buffer, std_y, false);
    for px in &mut buffer.px {
        *px = unpremultiply(*px);
    }
    buffer.tile_rect = None;
}

/// The three box windows as `(size, pixels before the output pixel)`. An even
/// size has no centre pixel: the first window leans left, the second right.
fn box_windows(std_dev: f64) -> Option<[(usize, usize); 3]> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let d = (std_dev * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor() as usize;
    if d == 0 {
        return None;
    }
    let centred = (d, d / 2);
    Some(if d % 2 == 1 {
        [centred; 3]
    } else {
        [centred, (d, d / 2 - 1), (d.saturating_add(1), d / 2)]
    })
}

fn blur_axis(ctx: &EvalCtx, buffer: &mut Buffer, std_dev: f64, horizontal: bool) {
    let Some(windows) = box_windows(std_dev) else {
        return;
    };
    let (len, lines) = if horizontal {
        (ctx.width, ctx.height)
    } else {
        (ctx.height, ctx.width)
    };
    if len == 0 {
        return;
    }
    let mut line = vec![[0.0_f32; 4]; len];
    let mut temp = vec![[0.0_f32; 4]; len];
    for li in 0..lines {
        for (i, slot) in line.iter_mut().enumerate() {
            let idx = if horizontal {
                li * ctx.width + i
            } else {
                i * ctx.width + li
            };
            *slot = buffer.px[idx];
        }
        for &(size, before) in &windows {
            box_blur_line(&line, &mut temp, size, before);
            std::mem::swap(&mut line, &mut temp);
        }
        for (i, slot) in line.iter().enumerate() {
            let idx = if horizontal {
                li * ctx.width + i
            } else {
                i * ctx.width + li
            };
            buffer.px[idx] = *slot;
        }
    }
}

fn box_blur_line(src: &[[f32; 4]], dst: &mut [[f32; 4]], d: usize, half_left: usize) {
    let len = src.len();
    if d <= 1 || len == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let half_right = d - half_left - 1;
    #[allow(clippy::cast_precision_loss)]
    let inv = 1.0 / d as f32;
    // Sliding window: for output index i the window is [i-half_left, i+half_right].
    let mut sum = [0.0_f32; 4];
    for px in &src[..len.min(half_right + 1)] {
        for c in 0..4 {
            sum[c] += px[c];
        }
    }
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = [sum[0] * inv, sum[1] * inv, sum[2] * inv, sum[3] * inv];
        let add = i + half_right + 1;
        if add < len {
            for c in 0..4 {
                sum[c] += src[add][c];
            }
        }
        if i >= half_left {
            let rm = i - half_left;
            for c in 0..4 {
                sum[c] -= src[rm][c];
            }
        }
    }
}

/// Spec: Filter Effects 1 §9.17 — tiles the input's subregion over the region.
fn tile(ctx: &EvalCtx, input: &Buffer) -> Buffer {
    let Some([tx0, ty0, tx1, ty1]) = input.tile_rect else {
        return input.clone();
    };
    let (tw, th) = (tx1.saturating_sub(tx0), ty1.saturating_sub(ty0));
    if tw == 0 || th == 0 {
        return input.clone();
    }
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        let sy = ty0 + (y + th - ty0 % th) % th;
        for x in 0..ctx.width {
            let sx = tx0 + (x + tw - tx0 % tw) % tw;
            out.px[y * ctx.width + x] = input.px[sy * ctx.width + sx];
        }
    }
    out
}

/// Spec: Filter Effects 1 §9.16 — erode/dilate on premultiplied values. The
/// box structuring element separates into one horizontal and one vertical
/// sliding min/max pass, so the cost is independent of the radius and a huge
/// radius produces its exact result (the extreme over the clamped window).
fn morphology(ctx: &EvalCtx, input: &Buffer, dilate: bool, rx: f64, ry: f64) -> Buffer {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (rx, ry) = (
        rx.max(0.0).round().min(1e9) as usize,
        ry.max(0.0).round().min(1e9) as usize,
    );
    if rx == 0 && ry == 0 {
        return input.clone();
    }
    let mut pre: Vec<[f32; 4]> = input.px.iter().map(|p| premultiply(*p)).collect();
    if rx > 0 {
        let mut line = vec![[0.0_f32; 4]; ctx.width];
        for y in 0..ctx.height {
            let row = &mut pre[y * ctx.width..(y + 1) * ctx.width];
            sliding_extreme(row, &mut line, rx, dilate);
            row.copy_from_slice(&line[..row.len()]);
        }
    }
    if ry > 0 && ctx.height > 0 {
        let mut column = vec![[0.0_f32; 4]; ctx.height];
        let mut out_column = vec![[0.0_f32; 4]; ctx.height];
        for x in 0..ctx.width {
            for y in 0..ctx.height {
                column[y] = pre[y * ctx.width + x];
            }
            sliding_extreme(&column, &mut out_column, ry, dilate);
            for y in 0..ctx.height {
                pre[y * ctx.width + x] = out_column[y];
            }
        }
    }
    Buffer {
        px: pre.into_iter().map(unpremultiply).collect(),
        tile_rect: None,
    }
}

/// Writes into `out[i]` the per-channel extreme of `src[i-radius ..= i+radius]`
/// (clamped to the line), using a monotonic wedge so each element enters and
/// leaves once.
fn sliding_extreme(src: &[[f32; 4]], out: &mut [[f32; 4]], radius: usize, maximum: bool) {
    let mut wedge: VecDeque<usize> = VecDeque::new();
    for channel in 0..4 {
        wedge.clear();
        let mut next = 0;
        for (index, slot) in out.iter_mut().enumerate().take(src.len()) {
            let end = index.saturating_add(radius).min(src.len() - 1);
            while next <= end {
                let value = src[next][channel];
                while wedge.back().is_some_and(|&back| {
                    if maximum {
                        src[back][channel] <= value
                    } else {
                        src[back][channel] >= value
                    }
                }) {
                    wedge.pop_back();
                }
                wedge.push_back(next);
                next += 1;
            }
            while wedge.front().is_some_and(|front| front + radius < index) {
                wedge.pop_front();
            }
            if let Some(&front) = wedge.front() {
                slot[channel] = src[front][channel];
            }
        }
    }
}

enum LightModel {
    Diffuse { constant: f64 },
    Specular { constant: f64, exponent: f64 },
}

/// Surface normal via the §9.10 Sobel kernels with one-sided differences at
/// the region edges, matching the previous analytic lighting pass.
fn surface_normal(
    ctx: &EvalCtx,
    alpha: &[f64],
    x: usize,
    y: usize,
    surface_scale: f64,
) -> [f64; 3] {
    let xs = [x > 0, true, x + 1 < ctx.width];
    let ys = [y > 0, true, y + 1 < ctx.height];
    let mut height = [[0.0_f64; 3]; 3];
    for (row, &in_y) in ys.iter().enumerate() {
        for (col, &in_x) in xs.iter().enumerate() {
            if in_x && in_y {
                let sx = x + col - 1;
                let sy = y + row - 1;
                height[row][col] = surface_scale * alpha[sy * ctx.width + sx];
            }
        }
    }
    let slope = |horizontal: bool, along: [bool; 3], across: [bool; 3]| {
        let start = usize::from(!along[0]);
        let end = 1 + usize::from(along[2]);
        if start == end {
            return 0.0;
        }
        let mut diff = 0.0;
        let mut weight = 0.0;
        for (i, &valid) in across.iter().enumerate() {
            if valid {
                let w = if i == 1 { 2.0 } else { 1.0 };
                let z = |j: usize| {
                    if horizontal {
                        height[i][j]
                    } else {
                        height[j][i]
                    }
                };
                diff += w * (z(end) - z(start));
                weight += w;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        {
            2.0 * diff / ((end - start) as f64 * weight)
        }
    };
    [-slope(true, xs, ys), -slope(false, ys, xs), height[1][1]]
}

fn light_vector(light: &SvgLightSource, px: f64, py: f64, z: f64) -> ([f64; 3], f64) {
    match light {
        SvgLightSource::Point { position } => {
            let d = [position[0] - px, position[1] - py, position[2] - z];
            (d, 1.0)
        }
        SvgLightSource::Distant { azimuth, elevation } => {
            let (az, el) = (azimuth.to_radians(), elevation.to_radians());
            ([az.cos() * el.cos(), az.sin() * el.cos(), el.sin()], 1.0)
        }
        SvgLightSource::Spot {
            position,
            points_at,
            exponent,
            cone_angle,
        } => {
            let d = [position[0] - px, position[1] - py, position[2] - z];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if len <= 0.0 {
                return (d, 0.0);
            }
            let unit = [d[0] / len, d[1] / len, d[2] / len];
            let s = [
                points_at[0] - position[0],
                points_at[1] - position[1],
                points_at[2] - position[2],
            ];
            let slen = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
            if slen <= 0.0 {
                return (d, 1.0);
            }
            let su = [s[0] / slen, s[1] / slen, s[2] / slen];
            let cos = -(unit[0] * su[0] + unit[1] * su[1] + unit[2] * su[2]);
            if cos <= 0.0 {
                return (d, 0.0);
            }
            if let Some(limit) = cone_angle
                && cos < limit.to_radians().cos()
            {
                return (d, 0.0);
            }
            (d, cos.powf(*exponent))
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn lighting(
    ctx: &EvalCtx,
    input: &Buffer,
    surface_scale: f64,
    model: &LightModel,
    color: Rgba,
    light: &SvgLightSource,
) -> Buffer {
    let alpha: Vec<f64> = input.px.iter().map(|p| f64::from(p[3])).collect();
    let tint = convert_color(color, ctx.linear);
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        for x in 0..ctx.width {
            #[allow(clippy::cast_precision_loss)]
            let (px, py) = (
                ctx.origin[0] + x as f64 + 0.5,
                ctx.origin[1] + y as f64 + 0.5,
            );
            let [nx, ny, z] = surface_normal(ctx, &alpha, x, y, surface_scale);
            let (d, spot) = light_vector(light, px, py, z);
            let dlen = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            let nlen = (nx * nx + ny * ny + 1.0).sqrt();
            let result = match *model {
                LightModel::Diffuse { constant } => {
                    let denominator = dlen * nlen;
                    let intensity = if denominator > 0.0 {
                        constant * ((nx * d[0] + ny * d[1] + d[2]) / denominator).max(0.0) * spot
                    } else {
                        0.0
                    };
                    #[allow(clippy::cast_possible_truncation)]
                    [
                        (f64::from(tint[0]) * intensity) as f32,
                        (f64::from(tint[1]) * intensity) as f32,
                        (f64::from(tint[2]) * intensity) as f32,
                        1.0,
                    ]
                }
                LightModel::Specular { constant, exponent } => {
                    // H = L_unit + (0, 0, 1); specular = ks * (N·H / |N||H|)^e.
                    if dlen <= 0.0 {
                        [0.0, 0.0, 0.0, 0.0]
                    } else {
                        let l = [d[0] / dlen, d[1] / dlen, d[2] / dlen];
                        let h = [l[0], l[1], l[2] + 1.0];
                        let hlen = (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt();
                        let ndoth = if hlen > 0.0 {
                            ((nx * h[0] + ny * h[1] + h[2]) / (nlen * hlen)).max(0.0)
                        } else {
                            0.0
                        };
                        let intensity = constant * ndoth.powf(exponent) * spot;
                        #[allow(clippy::cast_possible_truncation)]
                        let rgb = [
                            (f64::from(tint[0]) * intensity).clamp(0.0, 1.0) as f32,
                            (f64::from(tint[1]) * intensity).clamp(0.0, 1.0) as f32,
                            (f64::from(tint[2]) * intensity).clamp(0.0, 1.0) as f32,
                        ];
                        let a = rgb[0].max(rgb[1]).max(rgb[2]);
                        [rgb[0], rgb[1], rgb[2], a]
                    }
                }
            };
            out.px[y * ctx.width + x] = result;
        }
    }
    out
}

fn displacement(
    ctx: &EvalCtx,
    input: &Buffer,
    map: &Buffer,
    scale: f64,
    x_channel: usize,
    y_channel: usize,
) -> Buffer {
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        for x in 0..ctx.width {
            let m = map.px[y * ctx.width + x];
            #[allow(clippy::cast_precision_loss)]
            let sx = x as f64 + scale * (f64::from(m[x_channel.min(3)]) - 0.5);
            #[allow(clippy::cast_precision_loss)]
            let sy = y as f64 + scale * (f64::from(m[y_channel.min(3)]) - 0.5);
            #[allow(clippy::cast_possible_truncation)]
            let (ix, iy) = (sx.floor() as isize, sy.floor() as isize);
            if ix >= 0 && iy >= 0 {
                #[allow(clippy::cast_sign_loss)]
                let (ux, uy) = (ix as usize, iy as usize);
                if ux < ctx.width && uy < ctx.height {
                    out.px[y * ctx.width + x] = input.px[uy * ctx.width + ux];
                }
            }
        }
    }
    out
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
fn convolve(
    ctx: &EvalCtx,
    input: &Buffer,
    order_x: usize,
    order_y: usize,
    kernel: &[f64],
    divisor: f64,
    bias: f64,
    preserve_alpha: bool,
) -> Buffer {
    let target_x = order_x / 2;
    let target_y = order_y / 2;
    let pre: Vec<[f32; 4]> = input.px.iter().map(|p| premultiply(*p)).collect();
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        for x in 0..ctx.width {
            let mut sum = [0.0_f64; 4];
            for ky in 0..order_y {
                for kx in 0..order_x {
                    // Spec: the kernel is rotated 180° relative to the image.
                    let sx = x as isize + target_x as isize - kx as isize;
                    let sy = y as isize + target_y as isize - ky as isize;
                    // edgeMode duplicate: clamp to the nearest edge pixel.
                    #[allow(clippy::cast_sign_loss)]
                    let (ux, uy) = (
                        sx.clamp(0, ctx.width as isize - 1) as usize,
                        sy.clamp(0, ctx.height as isize - 1) as usize,
                    );
                    let k = kernel[ky * order_x + kx];
                    let p = if preserve_alpha {
                        input.px[uy * ctx.width + ux]
                    } else {
                        pre[uy * ctx.width + ux]
                    };
                    for c in 0..4 {
                        sum[c] += k * f64::from(p[c]);
                    }
                }
            }
            #[allow(clippy::cast_possible_truncation)]
            let mut result = [
                ((sum[0] / divisor + bias) as f32).clamp(0.0, 1.0),
                ((sum[1] / divisor + bias) as f32).clamp(0.0, 1.0),
                ((sum[2] / divisor + bias) as f32).clamp(0.0, 1.0),
                ((sum[3] / divisor + bias) as f32).clamp(0.0, 1.0),
            ];
            if preserve_alpha {
                result[3] = input.px[y * ctx.width + x][3];
                out.px[y * ctx.width + x] = result;
            } else {
                out.px[y * ctx.width + x] = unpremultiply(result);
            }
        }
    }
    out
}

/// Spec: Filter Effects 1 §9.18 — the Perlin turbulence function with the
/// normative lattice PRNG.
struct TurbulenceLattice {
    latticed: Vec<usize>,
    gradient: Vec<[[f64; 2]; 4]>,
}

const B_SIZE: usize = 256;

impl TurbulenceLattice {
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn new(seed: i32) -> Self {
        // Normative PRNG from Filter Effects 1 §9.18.
        let mut seed = i64::from(seed);
        if seed <= 0 {
            seed = -seed % (2_147_483_646) + 1;
        }
        if seed > 2_147_483_646 {
            seed = 2_147_483_646;
        }
        let mut random = move || {
            seed = 16_807 * (seed % 127_773) - 2_836 * (seed / 127_773);
            if seed <= 0 {
                seed += 2_147_483_647;
            }
            seed
        };
        let mut latticed = vec![0_usize; B_SIZE + B_SIZE + 2];
        let mut gradient = vec![[[0.0_f64; 2]; 4]; B_SIZE + B_SIZE + 2];
        for k in 0..B_SIZE {
            latticed[k] = k;
            for slot in &mut gradient[k] {
                let mut g = [0.0_f64; 2];
                for item in &mut g {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        *item = ((random() % (B_SIZE as i64 + B_SIZE as i64)) - B_SIZE as i64)
                            as f64
                            / B_SIZE as f64;
                    }
                }
                let s = (g[0] * g[0] + g[1] * g[1]).sqrt();
                if s > 0.0 {
                    g[0] /= s;
                    g[1] /= s;
                }
                *slot = g;
            }
        }
        let mut k = B_SIZE - 1;
        while k > 0 {
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            let j = (random() % B_SIZE as i64) as usize;
            latticed.swap(k, j);
            k -= 1;
        }
        for k in 0..B_SIZE + 2 {
            latticed[B_SIZE + k] = latticed[k];
            gradient[B_SIZE + k] = gradient[k];
        }
        Self { latticed, gradient }
    }

    fn noise2(&self, channel: usize, vx: f64, vy: f64) -> f64 {
        const BM: usize = 0xff;
        let t = vx + 4096.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bx0 = (t as usize) & BM;
        let bx1 = (bx0 + 1) & BM;
        let rx0 = t - t.floor();
        let rx1 = rx0 - 1.0;
        let t = vy + 4096.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let by0 = (t as usize) & BM;
        let by1 = (by0 + 1) & BM;
        let ry0 = t - t.floor();
        let ry1 = ry0 - 1.0;
        let i = self.latticed[bx0];
        let j = self.latticed[bx1];
        let b00 = self.latticed[i + by0];
        let b10 = self.latticed[j + by0];
        let b01 = self.latticed[i + by1];
        let b11 = self.latticed[j + by1];
        let sx = rx0 * rx0 * (3.0 - 2.0 * rx0);
        let sy = ry0 * ry0 * (3.0 - 2.0 * ry0);
        let dot = |b: usize, x: f64, y: f64| {
            let g = self.gradient[b][channel];
            g[0] * x + g[1] * y
        };
        let a = dot(b00, rx0, ry0) + sx * (dot(b10, rx1, ry0) - dot(b00, rx0, ry0));
        let b = dot(b01, rx0, ry1) + sx * (dot(b11, rx1, ry1) - dot(b01, rx0, ry1));
        a + sy * (b - a)
    }
}

fn turbulence(
    ctx: &EvalCtx,
    base_frequency: [f64; 2],
    octaves: u32,
    seed: i32,
    fractal_noise: bool,
) -> Buffer {
    let lattice = TurbulenceLattice::new(seed);
    let mut out = ctx.blank();
    for y in 0..ctx.height {
        for x in 0..ctx.width {
            #[allow(clippy::cast_precision_loss)]
            let (px, py) = (
                ctx.origin[0] + x as f64 + 0.5,
                ctx.origin[1] + y as f64 + 0.5,
            );
            let mut result = [0.0_f32; 4];
            for (channel, slot) in result.iter_mut().enumerate() {
                let mut sum = 0.0;
                let mut vx = px * base_frequency[0];
                let mut vy = py * base_frequency[1];
                let mut ratio = 1.0;
                for _ in 0..octaves {
                    let noise = lattice.noise2(channel, vx, vy);
                    sum += if fractal_noise {
                        noise / ratio
                    } else {
                        noise.abs() / ratio
                    };
                    vx *= 2.0;
                    vy *= 2.0;
                    ratio *= 2.0;
                }
                let value = if fractal_noise {
                    f64::midpoint(sum, 1.0)
                } else {
                    sum
                };
                #[allow(clippy::cast_possible_truncation)]
                {
                    *slot = (value as f32).clamp(0.0, 1.0);
                }
            }
            out.px[y * ctx.width + x] = result;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blurred_impulse_stays_centred_for_odd_and_even_windows() -> Result<(), String> {
        for std_dev in [1.0, 1.5, 2.0, 2.5, 4.0] {
            let mut line = vec![[0.0_f32; 4]; 41];
            line[20] = [1.0; 4];
            let mut next = line.clone();
            for (size, before) in box_windows(std_dev).ok_or("windows")? {
                box_blur_line(&line, &mut next, size, before);
                std::mem::swap(&mut line, &mut next);
            }
            for reach in 1..=20 {
                let (left, right) = (line[20 - reach][3], line[20 + reach][3]);
                assert!(
                    (left - right).abs() < 1e-6,
                    "{std_dev} at {reach}: {left} {right}"
                );
            }
        }
        Ok(())
    }

    fn noise(width: usize, height: usize) -> (EvalCtx, Buffer) {
        let ctx = EvalCtx {
            width,
            height,
            origin: [0.0, 0.0],
            linear: false,
        };
        let mut state = 7_u32;
        let mut next = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            f32::from(u8::try_from((state >> 16) & 0xff).unwrap_or(0)) / 255.0
        };
        let px = (0..width * height)
            .map(|_| [next(), next(), next(), next()])
            .collect();
        (
            ctx,
            Buffer {
                px,
                tile_rect: None,
            },
        )
    }

    /// The box extreme read pixel by pixel from the definition.
    fn window_extreme(ctx: &EvalCtx, input: &Buffer, dilate: bool, r: [usize; 2]) -> Buffer {
        let mut out = ctx.blank();
        for y in 0..ctx.height {
            for x in 0..ctx.width {
                let mut extreme = premultiply(input.px[y * ctx.width + x]);
                for sy in y.saturating_sub(r[1])..=(y + r[1]).min(ctx.height - 1) {
                    for sx in x.saturating_sub(r[0])..=(x + r[0]).min(ctx.width - 1) {
                        let px = premultiply(input.px[sy * ctx.width + sx]);
                        for (slot, value) in extreme.iter_mut().zip(px) {
                            *slot = if dilate {
                                slot.max(value)
                            } else {
                                slot.min(value)
                            };
                        }
                    }
                }
                out.px[y * ctx.width + x] = unpremultiply(extreme);
            }
        }
        out
    }

    #[test]
    fn morphology_matches_the_window_extreme_for_every_radius() {
        let (ctx, input) = noise(23, 17);
        for dilate in [false, true] {
            for (rx, ry) in [(1, 0), (0, 2), (3, 2), (11, 16), (40, 5)] {
                #[allow(clippy::cast_precision_loss)]
                let actual = morphology(&ctx, &input, dilate, rx as f64, ry as f64);
                assert_eq!(
                    actual.px,
                    window_extreme(&ctx, &input, dilate, [rx, ry]).px,
                    "dilate {dilate} radius {rx},{ry}"
                );
            }
        }
    }

    #[test]
    fn a_radius_past_the_image_takes_the_extreme_of_the_whole_image() {
        let (ctx, input) = noise(780, 580);
        let mut largest = [0.0_f32; 4];
        for px in &input.px {
            for (slot, value) in largest.iter_mut().zip(premultiply(*px)) {
                *slot = slot.max(value);
            }
        }
        let dilated = morphology(&ctx, &input, true, 100_000.0, 1e300);
        assert_eq!(dilated.px, vec![unpremultiply(largest); input.px.len()]);
    }
}
