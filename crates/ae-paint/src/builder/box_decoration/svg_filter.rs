//! SVG filter graph evaluation over rasterized groups.
//!
//! Spec: Filter Effects Module Level 1 §§8–10 and SVG 2 §14. A filtered
//! group's content is rasterized through the ordinary display-command
//! rasterizer, the graphs run over that buffer, and the result is one image
//! display item, so filtered content works in every tiled CPU raster path.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;

use ae_css::Rgba;
use ae_css::color::{linear_to_srgb, srgb_to_linear};
use ae_layout::{
    SvgBlendMode, SvgCompositeOp, SvgDraw, SvgFilterGraph, SvgFilterInput, SvgFilterKind,
    SvgFilterPrimitive, SvgGroupDraw, SvgLightSource, SvgTransferFn,
};
use ae_raster::scene::{Image, pixel_byte_len};

use super::BoxRect;
use super::svg::{Frame, MAX_SURFACE_PIXELS, SvgPainter, rasterize_kinds};
use crate::display::ImageTile;

/// Pixels of primitive results one graph may hold at the same time.
const MAX_LIVE_PIXELS: usize = 4 * MAX_SURFACE_PIXELS;
/// Primitives one pass over the filter's pixels pays for.
const PRIMITIVES_PER_CHARGE: usize = 16;

/// What became of a filtered group.
pub(super) enum FilteredGroup {
    /// The filter output, placed in the target.
    Tile(ImageTile),
    /// The filter region is not visible.
    Empty,
    /// The filter needs more memory than the document may use.
    Refused,
}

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
    /// Whether the content continues past the left, top, right, and bottom
    /// buffer edge. Past any other edge it is transparent.
    continues: [bool; 4],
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

/// The buffer a filter runs in: `[x0, y0, x1, y1]` in viewport coordinates.
type WorkArea = [f64; 4];

/// The pixels every region of `graphs` covers, limited to `limit`.
fn work_area(graphs: &[SvgFilterGraph], limit: WorkArea) -> Option<WorkArea> {
    let mut area = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for graph in graphs {
        let [x, y, width, height] = graph.region;
        area[0] = area[0].min(x);
        area[1] = area[1].min(y);
        area[2] = area[2].max(x + width);
        area[3] = area[3].max(y + height);
    }
    let area = [
        area[0].floor().max(limit[0].floor()),
        area[1].floor().max(limit[1].floor()),
        area[2].ceil().min(limit[2].ceil()),
        area[3].ceil().min(limit[3].ceil()),
    ];
    (area[2] > area[0] && area[3] > area[1]).then_some(area)
}

/// How far, on each axis, output can depend on input around it.
fn graph_reach(graphs: &[SvgFilterGraph]) -> [f64; 2] {
    let mut reach = [0.0_f64; 2];
    for primitive in graphs.iter().flat_map(|graph| &graph.primitives) {
        let [x, y] = match &primitive.kind {
            SvgFilterKind::GaussianBlur { std_x, std_y } => [3.0 * std_x, 3.0 * std_y],
            SvgFilterKind::Offset { dx, dy } => [dx.abs(), dy.abs()],
            SvgFilterKind::DropShadow {
                dx,
                dy,
                std_x,
                std_y,
                ..
            } => [dx.abs() + 3.0 * std_x, dy.abs() + 3.0 * std_y],
            SvgFilterKind::Morphology {
                radius_x, radius_y, ..
            } => [*radius_x, *radius_y],
            SvgFilterKind::DisplacementMap { scale, .. } => [scale.abs() / 2.0; 2],
            #[allow(clippy::cast_precision_loss)]
            SvgFilterKind::ConvolveMatrix {
                order_x, order_y, ..
            } => [*order_x as f64, *order_y as f64],
            SvgFilterKind::DiffuseLighting { .. } | SvgFilterKind::SpecularLighting { .. } => {
                [1.0; 2]
            }
            _ => [0.0; 2],
        };
        reach[0] += x;
        reach[1] += y;
    }
    reach
}

impl SvgPainter<'_> {
    /// Rasterizes a group's content and runs its filter graphs over it.
    pub(super) fn filtered_group(&mut self, frame: Frame, group: &SvgGroupDraw) -> FilteredGroup {
        let [left, top] = frame.origin;
        let shown = [
            frame.visible.x0 - left,
            frame.visible.y0 - top,
            frame.visible.x1 - left,
            frame.visible.y1 - top,
        ];
        if work_area(&group.filter, shown).is_none() {
            return FilteredGroup::Empty;
        }
        // Content just outside the visible area still blurs or moves into it.
        let [reach_x, reach_y] = graph_reach(&group.filter);
        let widened = [
            shown[0] - reach_x,
            shown[1] - reach_y,
            shown[2] + reach_x,
            shown[3] + reach_y,
        ];
        let Some(area) = [widened, shown].into_iter().find_map(|limit| {
            work_area(&group.filter, limit).filter(|area| self.charge_filter(*area, &group.filter))
        }) else {
            return FilteredGroup::Refused;
        };
        let Some(image) = self.filter_area(group, area) else {
            return FilteredGroup::Refused;
        };
        let rect = BoxRect {
            x0: area[0] + left,
            y0: area[1] + top,
            x1: area[2] + left,
            y1: area[3] + top,
        };
        match rect.raster() {
            Some(rect) => FilteredGroup::Tile(ImageTile {
                rect,
                image: Arc::new(image),
            }),
            None => FilteredGroup::Empty,
        }
    }

    /// Takes the filter's pixels from the document budget, if they fit.
    fn charge_filter(&mut self, area: WorkArea, graphs: &[SvgFilterGraph]) -> bool {
        let Some(pixels) = area_size(area)
            .and_then(|(width, height)| pixel_byte_len(width, height).ok())
            .map(|bytes| bytes / 4)
        else {
            return false;
        };
        let passes: usize = graphs
            .iter()
            .map(|graph| {
                graph
                    .primitives
                    .len()
                    .div_ceil(PRIMITIVES_PER_CHARGE)
                    .max(1)
            })
            .sum();
        let live = graphs.iter().map(peak_live_results).max().unwrap_or(0);
        if live
            .checked_mul(pixels)
            .is_none_or(|held| held > MAX_LIVE_PIXELS)
        {
            return false;
        }
        let Some(total) = pixels
            .checked_mul(passes)
            .and_then(|used| used.checked_add(self.diagnostics.svg_surface_pixels))
            .filter(|total| *total <= self.surface_limit)
        else {
            return false;
        };
        self.diagnostics.svg_surface_pixels = total;
        true
    }

    fn filter_area(&mut self, group: &SvgGroupDraw, area: WorkArea) -> Option<Image> {
        let (width, height) = area_size(area)?;
        let origin = [area[0], area[1]];
        let mut kinds = Vec::new();
        let content = Frame {
            origin: [-origin[0], -origin[1]],
            visible: BoxRect {
                x0: 0.0,
                y0: 0.0,
                x1: area[2] - area[0],
                y1: area[3] - area[1],
            },
        };
        self.collect(content, &group.draws, &mut kinds);
        let source = rasterize_kinds(width, height, &kinds)?;
        let mut buffer = Buffer {
            px: source
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| px.map(|channel| f32::from(channel) / 255.0))
                .collect(),
            tile_rect: None,
        };
        for graph in &group.filter {
            let [x, y, w, h] = graph.region;
            let ctx = EvalCtx {
                width: width as usize,
                height: height as usize,
                origin,
                linear: graph.linear_rgb,
                continues: [x < area[0], y < area[1], x + w > area[2], y + h > area[3]],
            };
            // Spec: Filter Effects 1 §8.2 — the region is a hard clip on the
            // filter's input and output.
            let region = clip_rect_to_buffer(&ctx, graph.region);
            clip_buffer(&ctx, &mut buffer, region);
            buffer.tile_rect = Some(region);
            for px in &mut buffer.px {
                for channel in &mut px[..3] {
                    *channel = decode_channel(*channel, ctx.linear);
                }
            }
            let pictures = graph
                .primitives
                .iter()
                .map(|primitive| match &primitive.kind {
                    SvgFilterKind::Image { content } => self.picture(&ctx, &content.0).map(Some),
                    _ => Some(None),
                })
                .collect::<Option<Vec<_>>>()?;
            buffer = evaluate_graph(&ctx, &buffer, graph, pictures)?;
            clip_buffer(&ctx, &mut buffer, region);
            for px in &mut buffer.px {
                for channel in &mut px[..3] {
                    *channel = encode_channel(f64::from(*channel), ctx.linear);
                }
            }
        }
        let mut out = Vec::new();
        out.try_reserve_exact(pixel_byte_len(width, height).ok()?)
            .ok()?;
        for [r, g, b, a] in buffer.px {
            out.extend_from_slice(&Rgba::new(r, g, b, a).to_u8_rgba());
        }
        Image::new(width, height, out).ok()
    }
}

impl SvgPainter<'_> {
    /// The pixels of one `feImage`'s draws, in the graph's color space.
    fn picture(&mut self, ctx: &EvalCtx, draws: &[SvgDraw]) -> Option<Buffer> {
        let width = u32::try_from(ctx.width).ok()?;
        let height = u32::try_from(ctx.height).ok()?;
        let frame = Frame {
            origin: [-ctx.origin[0], -ctx.origin[1]],
            visible: BoxRect {
                x0: 0.0,
                y0: 0.0,
                x1: f64::from(width),
                y1: f64::from(height),
            },
        };
        let mut kinds = Vec::new();
        self.collect(frame, draws, &mut kinds);
        let image = rasterize_kinds(width, height, &kinds)?;
        let px = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                let [r, g, b, a] = px.map(|channel| f32::from(channel) / 255.0);
                [
                    decode_channel(r, ctx.linear),
                    decode_channel(g, ctx.linear),
                    decode_channel(b, ctx.linear),
                    a,
                ]
            })
            .collect();
        Some(Buffer {
            px,
            tile_rect: None,
        })
    }
}

/// Pixel dimensions of a non-empty area.
fn area_size([x0, y0, x1, y1]: WorkArea) -> Option<(u32, u32)> {
    let fits = |length: f64| length >= 1.0 && length <= f64::from(u32::MAX);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (fits(x1 - x0) && fits(y1 - y0)).then_some(((x1 - x0) as u32, (y1 - y0) as u32))
}

fn source_alpha(source: &Buffer) -> Buffer {
    Buffer {
        px: source.px.iter().map(|p| [0.0, 0.0, 0.0, p[3]]).collect(),
        tile_rect: source.tile_rect,
    }
}

/// How many later primitives read each primitive's output.
fn read_counts(graph: &SvgFilterGraph) -> Vec<usize> {
    let mut reads = vec![0; graph.primitives.len()];
    for input in graph.primitives.iter().flat_map(SvgFilterPrimitive::inputs) {
        if let SvgFilterInput::Primitive(index) = input {
            reads[index] += 1;
        }
    }
    reads
}

/// Drops the outputs `primitive` was the last to read.
fn release_inputs<T>(
    primitive: &SvgFilterPrimitive,
    reads: &mut [usize],
    results: &mut [Option<T>],
) {
    for input in primitive.inputs() {
        if let SvgFilterInput::Primitive(index) = input {
            reads[index] -= 1;
            if reads[index] == 0 {
                results[index] = None;
            }
        }
    }
}

/// The most primitive outputs [`evaluate_graph`] holds at once.
fn peak_live_results(graph: &SvgFilterGraph) -> usize {
    let mut reads = read_counts(graph);
    let mut results = vec![None; graph.primitives.len()];
    let (mut live, mut peak) = (0, 0);
    for (index, primitive) in graph.primitives.iter().enumerate() {
        results[index] = Some(());
        live += 1;
        peak = peak.max(live);
        let inputs = primitive.inputs();
        release_inputs(primitive, &mut reads, &mut results);
        live -= inputs
            .iter()
            .enumerate()
            .filter(|(position, input)| {
                matches!(input, SvgFilterInput::Primitive(earlier)
                    if results[*earlier].is_none() && !inputs[..*position].contains(input))
            })
            .count();
    }
    peak
}

/// Runs `graph` over `source`; `pictures` holds the output of each `feImage`
/// at its primitive's index.
fn evaluate_graph(
    ctx: &EvalCtx,
    source: &Buffer,
    graph: &SvgFilterGraph,
    pictures: Vec<Option<Buffer>>,
) -> Option<Buffer> {
    if graph.primitives.is_empty() {
        // Spec: Filter Effects 1 §5 — a filter with no primitives has no
        // filter primitive tree, so the element renders nothing.
        return Some(ctx.blank());
    }
    let mut reads = read_counts(graph);
    let mut results: Vec<Option<Buffer>> = vec![None; graph.primitives.len()];
    let mut pictures = pictures.into_iter();
    for (index, primitive) in graph.primitives.iter().enumerate() {
        let mut result = match pictures.next().flatten() {
            Some(picture) => picture,
            None => apply_primitive(ctx, source, primitive, &results)?,
        };
        if let Some(sub) = primitive.subregion {
            let local = clip_rect_to_buffer(ctx, sub);
            clip_buffer(ctx, &mut result, local);
            result.tile_rect = Some(local);
        }
        results[index] = Some(result);
        release_inputs(primitive, &mut reads, &mut results);
    }
    results.pop().flatten()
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
    input: SvgFilterInput,
    results: &'a [Option<Buffer>],
) -> Option<Cow<'a, Buffer>> {
    Some(match input {
        SvgFilterInput::SourceGraphic => Cow::Borrowed(source),
        SvgFilterInput::SourceAlpha => Cow::Owned(source_alpha(source)),
        SvgFilterInput::Primitive(index) => Cow::Borrowed(results.get(index)?.as_ref()?),
    })
}

fn apply_primitive(
    ctx: &EvalCtx,
    source: &Buffer,
    primitive: &SvgFilterPrimitive,
    results: &[Option<Buffer>],
) -> Option<Buffer> {
    let input = || resolve_input(source, primitive.input, results);
    let input2 = || resolve_input(source, primitive.input2, results);
    Some(match &primitive.kind {
        // Drawn before the graph runs.
        SvgFilterKind::Image { .. } => return None,
        SvgFilterKind::Flood { color } => {
            let fill = convert_color(*color, ctx.linear);
            Buffer {
                px: vec![fill; ctx.width * ctx.height],
                tile_rect: None,
            }
        }
        SvgFilterKind::GaussianBlur { std_x, std_y } => {
            let mut buf = input()?.into_owned();
            gaussian_blur(ctx, &mut buf, *std_x, *std_y);
            buf
        }
        SvgFilterKind::Offset { dx, dy } => offset(ctx, input()?.as_ref(), *dx, *dy),
        SvgFilterKind::Merge { inputs } => {
            let mut acc = ctx.blank();
            for item in inputs {
                let layer = resolve_input(source, *item, results)?;
                composite_over(&mut acc, &layer);
            }
            acc
        }
        SvgFilterKind::Composite { op, k } => {
            let a = input()?;
            let b = input2()?;
            composite(&a, &b, *op, *k)
        }
        SvgFilterKind::ColorMatrix { matrix } => color_matrix(input()?.as_ref(), matrix),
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
        } => drop_shadow(ctx, input()?.as_ref(), [*dx, *dy], [*std_x, *std_y], *color),
        SvgFilterKind::Tile => tile(ctx, input()?.as_ref()),
        SvgFilterKind::ComponentTransfer { functions } => {
            component_transfer(input()?.into_owned(), functions)
        }
        SvgFilterKind::Morphology {
            dilate,
            radius_x,
            radius_y,
        } => morphology(ctx, input()?.as_ref(), *dilate, *radius_x, *radius_y),
        SvgFilterKind::DiffuseLighting { .. } | SvgFilterKind::SpecularLighting { .. } => {
            light_surface(ctx, input()?.as_ref(), &primitive.kind)?
        }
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
            input()?.as_ref(),
            *order_x,
            *order_y,
            kernel,
            *divisor,
            *bias,
            *preserve_alpha,
        ),
    })
}

/// Spec: Filter Effects 1 §9.11.
fn drop_shadow(
    ctx: &EvalCtx,
    source: &Buffer,
    [dx, dy]: [f64; 2],
    [std_x, std_y]: [f64; 2],
    color: Rgba,
) -> Buffer {
    let mut shadow = source_alpha(source);
    gaussian_blur(ctx, &mut shadow, std_x, std_y);
    let tint = convert_color(color, ctx.linear);
    for px in &mut shadow.px {
        *px = [tint[0], tint[1], tint[2], px[3] * tint[3]];
    }
    let mut out = offset(ctx, &shadow, dx, dy);
    composite_over(&mut out, source);
    out
}

/// Spec: Filter Effects 1 §9.8.
fn component_transfer(mut buffer: Buffer, functions: &[SvgTransferFn; 4]) -> Buffer {
    for px in &mut buffer.px {
        for (channel, func) in px.iter_mut().zip(functions) {
            *channel = transfer(*channel, func);
        }
    }
    buffer
}

/// Spec: Filter Effects 1 §§9.12 and 9.18 — the two lighting primitives.
fn light_surface(ctx: &EvalCtx, input: &Buffer, kind: &SvgFilterKind) -> Option<Buffer> {
    let (surface_scale, model, color, light) = match kind {
        SvgFilterKind::DiffuseLighting {
            surface_scale,
            diffuse_constant,
            color,
            light,
        } => (
            surface_scale,
            LightModel::Diffuse {
                constant: *diffuse_constant,
            },
            color,
            light,
        ),
        SvgFilterKind::SpecularLighting {
            surface_scale,
            specular_constant,
            specular_exponent,
            color,
            light,
        } => (
            surface_scale,
            LightModel::Specular {
                constant: *specular_constant,
                exponent: *specular_exponent,
            },
            color,
            light,
        ),
        _ => return None,
    };
    Some(lighting(ctx, input, *surface_scale, &model, *color, light))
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
/// sliding min/max pass, so the cost is independent of the radius. A window
/// that passes the end of the content reads transparent black there.
fn morphology(ctx: &EvalCtx, input: &Buffer, dilate: bool, rx: f64, ry: f64) -> Buffer {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (rx, ry) = (
        rx.max(0.0).round().min(1e9) as usize,
        ry.max(0.0).round().min(1e9) as usize,
    );
    if rx == 0 && ry == 0 {
        return input.clone();
    }
    let [left, top, right, bottom] = ctx.continues;
    let mut pre: Vec<[f32; 4]> = input.px.iter().map(|p| premultiply(*p)).collect();
    if rx > 0 {
        let mut line = vec![[0.0_f32; 4]; ctx.width];
        for y in 0..ctx.height {
            let row = &mut pre[y * ctx.width..(y + 1) * ctx.width];
            sliding_extreme(row, &mut line, rx, dilate, [left, right]);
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
            sliding_extreme(&column, &mut out_column, ry, dilate, [top, bottom]);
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
/// using a monotonic wedge so each element enters and leaves once. `continues`
/// tells for each end whether the values past it are unknown and ignored, or
/// zero.
fn sliding_extreme(
    src: &[[f32; 4]],
    out: &mut [[f32; 4]],
    radius: usize,
    maximum: bool,
    continues: [bool; 2],
) {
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
            let past_start = index < radius && !continues[0];
            let past_end = radius >= src.len() - index && !continues[1];
            slot[channel] = match wedge.front() {
                // Premultiplied values are never negative, so an outside zero
                // only matters for the minimum.
                Some(&front) if maximum || !past_start && !past_end => src[front][channel],
                _ => 0.0,
            };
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
            continues: [true, false, false, true],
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
                // The noise continues past the left and bottom edges only.
                if !dilate && (y < r[1] || x + r[0] >= ctx.width) {
                    continue;
                }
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
