//! SVG filter graph evaluation over rasterized groups.
//!
//! Spec: Filter Effects Module Level 1 §§8–10 and SVG 2 §14. A filtered group
//! is one display item. When the list is lowered, its content is rasterized at
//! device resolution, only where it shows, in strips; the graphs run over each
//! strip and the result is drawn as images. A filter that would cost too much
//! runs at a lower resolution, and one that cannot run leaves its content
//! unfiltered, so nothing disappears.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ae_css::Rgba;
use ae_css::color::{linear_to_srgb, srgb_to_linear};
use ae_layout::{
    SvgBlendMode, SvgCompositeOp, SvgFilterGraph, SvgFilterInput, SvgFilterKind,
    SvgFilterPrimitive, SvgGroupDraw, SvgLightSource, SvgTransferFn, run_nested,
};
use ae_raster::scene::{Image, pixel_byte_len};
use ae_raster::{AffineTransform, CpuRasterizer, DisplayCommand, DisplayScene, LinearColor, Rect};

use super::BoxRect;
use super::svg::{Frame, MAX_SURFACE_PIXELS, SvgPainter, nesting};
use crate::display::DisplayItemKind;

// The limits bound the memory in flight and the work of one frame, not the
// area of the document.

/// Pixels of primitive results one graph may hold at the same time.
const MAX_LIVE_PIXELS: usize = 4 * MAX_SURFACE_PIXELS;
/// Rows of one evaluation; a taller filter runs strip by strip.
const STRIP_ROWS: f64 = 1024.0;
/// Pixel operations one filtered group may take before it loses resolution.
const MAX_GROUP_WORK: f64 = (1u64 << 29) as f64;
/// Pixel operations the filters of one lowered scene may take.
const MAX_SCENE_WORK: f64 = (1u64 << 32) as f64;
/// Filtered pixels one lowered scene keeps, at four bytes each, when four
/// times its own pixel count is less than this.
const MIN_RETAINED_PIXELS: f64 = (1u64 << 26) as f64;

/// Content that a filter processes when the display list is lowered.
#[derive(Debug)]
pub struct FilteredContent {
    /// The content, in the coordinates of the SVG viewport that owns it.
    layers: Vec<DisplayItemKind>,
    /// What each `feImage` draws, by graph and then primitive.
    pictures: Vec<Vec<Option<Vec<DisplayItemKind>>>>,
    /// Graphs in viewport coordinates, applied in order.
    graphs: Vec<SvgFilterGraph>,
    /// Where the viewport's coordinates start in local paint space.
    origin: [f64; 2],
    /// The part of the viewport the result shows.
    shown: [f64; 4],
    /// The element's `opacity`, which applies to the result.
    opacity: f32,
    /// How deeply groups nest inside the content, which lowering recurses over.
    depth: usize,
    /// The last images, for lowering the same view again.
    cache: Mutex<Option<CachedTiles>>,
}

impl PartialEq for FilteredContent {
    fn eq(&self, other: &Self) -> bool {
        self.layers == other.layers
            && self.pictures == other.pictures
            && self.graphs == other.graphs
            && self.origin == other.origin
            && self.shown == other.shown
            && self.opacity.to_bits() == other.opacity.to_bits()
    }
}

#[derive(Debug)]
struct CachedTiles {
    view: [u64; 7],
    tiles: Vec<(Rect, Arc<Image>)>,
}

impl FilteredContent {
    /// The local rectangle the filter output can cover.
    pub(crate) fn bounds(&self) -> Option<Rect> {
        let area = work_area(&self.graphs, self.shown)?;
        BoxRect {
            x0: area[0] + self.origin[0],
            y0: area[1] + self.origin[1],
            x1: area[2] + self.origin[0],
            y1: area[3] + self.origin[1],
        }
        .raster()
    }

    /// The content to draw when the filter cannot run.
    pub(crate) fn unfiltered(&self) -> (&[DisplayItemKind], [f64; 2], f32) {
        (&self.layers, self.origin, self.opacity)
    }

    /// How deeply the filtered content nests.
    pub(crate) fn depth(&self) -> usize {
        self.depth
    }
}

/// What one lowering has spent on filters.
pub(crate) struct FilterPass {
    /// The size of the scene being lowered into.
    pub(crate) scene: [f64; 2],
    /// Filters this lowering is inside.
    nested: usize,
    work: f64,
    retained: f64,
}

impl FilterPass {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            scene: [f64::from(width), f64::from(height)],
            nested: 0,
            work: 0.0,
            retained: 0.0,
        }
    }

    fn retains(&mut self, pixels: f64) -> bool {
        let limit = (4.0 * self.scene[0] * self.scene[1]).max(MIN_RETAINED_PIXELS);
        let total = self.retained + pixels;
        if total > limit {
            return false;
        }
        self.retained = total;
        true
    }
}

impl SvgPainter<'_> {
    /// Collects a filtered group's content; the filter runs at lowering.
    pub(super) fn filtered_group(
        &mut self,
        frame: Frame,
        group: &SvgGroupDraw,
        opacity: f32,
    ) -> Option<FilteredContent> {
        let [left, top] = frame.origin;
        let shown = [
            frame.visible.x0 - left,
            frame.visible.y0 - top,
            frame.visible.x1 - left,
            frame.visible.y1 - top,
        ];
        work_area(&group.filter, shown)?;
        // Content just outside the visible area still blurs or moves into it.
        let [reach_x, reach_y] = graph_reach(&group.filter);
        let content = Frame {
            origin: [0.0, 0.0],
            visible: BoxRect {
                x0: shown[0] - reach_x,
                y0: shown[1] - reach_y,
                x1: shown[2] + reach_x,
                y1: shown[3] + reach_y,
            },
        };
        let mut layers = Vec::new();
        self.collect(content, &group.draws, &mut layers);
        let pictures = group
            .filter
            .iter()
            .map(|graph| {
                graph
                    .primitives
                    .iter()
                    .map(|primitive| match &primitive.kind {
                        SvgFilterKind::Image { content: draws } => {
                            let mut kinds = Vec::new();
                            self.collect(content, &draws.0, &mut kinds);
                            Some(kinds)
                        }
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        Some(FilteredContent {
            layers,
            pictures,
            graphs: group.filter.clone(),
            origin: frame.origin,
            shown,
            opacity,
            depth: nesting(&group.draws),
            cache: Mutex::new(None),
        })
    }
}

/// How the content of one filtered group maps into device pixels.
struct View {
    /// Filter pixels per viewport unit.
    resolution: f64,
    /// Filter pixel of the viewport's origin.
    offset: [f64; 2],
    /// Device pixels per filter pixel.
    pixel: f64,
    /// Device position of filter pixel `(0, 0)`.
    device: [f64; 2],
    /// The filter pixels that show.
    shown: WorkArea,
}

impl View {
    /// `None` when nothing of the content is inside the scene and `clip`.
    fn new(
        content: &FilteredContent,
        transform: AffineTransform,
        clip: Option<Rect>,
        scene: [f64; 2],
    ) -> Option<Self> {
        let scale = f64::from(transform.a.hypot(transform.b));
        if !(scale > 0.0 && scale.is_finite()) {
            return None;
        }
        let corner = [
            scale * content.origin[0] + f64::from(transform.e),
            scale * content.origin[1] + f64::from(transform.f),
        ];
        let device = corner.map(f64::floor);
        let offset = [corner[0] - device[0], corner[1] - device[1]];
        let mut limit = [0.0, 0.0, scene[0], scene[1]];
        if let Some(clip) = clip {
            limit = [
                limit[0].max(f64::from(clip.x0)),
                limit[1].max(f64::from(clip.y0)),
                limit[2].min(f64::from(clip.x1)),
                limit[3].min(f64::from(clip.y1)),
            ];
        }
        let shown = [
            (scale * content.shown[0] + offset[0])
                .max(limit[0] - device[0])
                .floor(),
            (scale * content.shown[1] + offset[1])
                .max(limit[1] - device[1])
                .floor(),
            (scale * content.shown[2] + offset[0])
                .min(limit[2] - device[0])
                .ceil(),
            (scale * content.shown[3] + offset[1])
                .min(limit[3] - device[1])
                .ceil(),
        ];
        (shown[2] > shown[0] && shown[3] > shown[1]).then_some(Self {
            resolution: scale,
            offset,
            pixel: 1.0,
            device,
            shown,
        })
    }

    /// The same view at `factor` of the resolution.
    fn coarser(&self, factor: f64) -> Self {
        Self {
            resolution: self.resolution * factor,
            offset: self.offset.map(|offset| offset * factor),
            pixel: self.pixel / factor,
            device: self.device,
            shown: [
                (self.shown[0] * factor).floor(),
                (self.shown[1] * factor).floor(),
                (self.shown[2] * factor).ceil(),
                (self.shown[3] * factor).ceil(),
            ],
        }
    }

    /// The device rectangle of filter pixels `area`.
    fn place(&self, area: WorkArea) -> Option<Rect> {
        BoxRect {
            x0: self.device[0] + area[0] * self.pixel,
            y0: self.device[1] + area[1] * self.pixel,
            x1: self.device[0] + area[2] * self.pixel,
            y1: self.device[1] + area[3] * self.pixel,
        }
        .raster()
    }

    fn key(&self) -> [u64; 7] {
        [
            self.resolution,
            self.offset[0],
            self.offset[1],
            self.shown[0],
            self.shown[1],
            self.shown[2],
            self.shown[3],
        ]
        .map(f64::to_bits)
    }
}

/// Tiles of `content` for `view`, evaluated on the stack sized for the
/// content's nesting.
fn compute_tiles(
    content: &FilteredContent,
    view: &View,
    pass: &mut FilterPass,
) -> Option<Vec<(Rect, Arc<Image>)>> {
    let mut tiles = None;
    // A group inside another runs on the stack sized for the outer one.
    if pass.nested > 0 {
        tiles = filter_tiles(content, view, pass);
    } else {
        run_nested(content.depth, || tiles = filter_tiles(content, view, pass));
    }
    tiles
}

/// Appends the images of `content` under `transform`. `false` when the filter
/// cannot run within the frame's limits, so the caller draws the content bare.
pub(crate) fn lower_filtered(
    content: &FilteredContent,
    transform: AffineTransform,
    opacity: f32,
    clip: Option<Rect>,
    pass: &mut FilterPass,
    commands: &mut Vec<DisplayCommand>,
) -> bool {
    let Some(view) = View::new(content, transform, clip, pass.scene) else {
        return true;
    };
    let key = view.key();
    let cached = content.cache.lock().ok().and_then(|cache| {
        cache
            .as_ref()
            .filter(|cached| cached.view == key)
            .map(|cached| cached.tiles.clone())
    });
    let Some(tiles) = cached.or_else(|| compute_tiles(content, &view, pass)) else {
        return false;
    };
    let pixels: f64 = tiles
        .iter()
        .map(|(_, image)| f64::from(image.width) * f64::from(image.height))
        .sum();
    if !pass.retains(pixels) {
        return false;
    }
    commands.extend(tiles.iter().map(|(rect, image)| DisplayCommand::Image {
        rect: *rect,
        image: Arc::clone(image),
        opacity: opacity * content.opacity,
        clip,
    }));
    if let Ok(mut cache) = content.cache.lock() {
        *cache = Some(CachedTiles { view: key, tiles });
    }
    true
}

/// Tiles of `content` under `transform` without using the display-list cache.
///
/// A 3D-projected group rasterizes its filter in local space and samples the
/// tiles through the plane homography, which needs fresh tile rectangles for
/// its own local view.
pub(crate) fn lower_filtered_local(
    content: &FilteredContent,
    transform: AffineTransform,
    pass: &mut FilterPass,
) -> Option<Vec<(Rect, Arc<Image>)>> {
    let view = View::new(content, transform, None, pass.scene)?;
    let tiles = compute_tiles(content, &view, pass)?;
    let pixels: f64 = tiles
        .iter()
        .map(|(_, image)| f64::from(image.width) * f64::from(image.height))
        .sum();
    pass.retains(pixels).then_some(tiles)
}

/// Runs the filter over every strip of `view`, at lower resolution when the
/// work or the memory asks for it.
fn filter_tiles(
    content: &FilteredContent,
    view: &View,
    pass: &mut FilterPass,
) -> Option<Vec<(Rect, Arc<Image>)>> {
    let cost: f64 = content.graphs.iter().map(cost_per_pixel).sum();
    let live = content
        .graphs
        .iter()
        .map(peak_live_results)
        .max()
        .unwrap_or(0)
        .max(1);
    let full = mapped(&content.graphs, view);
    let [reach_x, reach_y] = graph_reach(&full);
    let rows = view.shown[3] - view.shown[1];
    // A filter inside another takes its area at once: strips within strips
    // would evaluate the innermost content exponentially often.
    let strip_rows = if pass.nested > 0 { rows } else { STRIP_ROWS };
    let strips = (rows / strip_rows).ceil().max(1.0);
    // One strip and what reaches into it, within the filter regions.
    let around = [
        view.shown[0] - reach_x,
        view.shown[1] - reach_y,
        view.shown[2] + reach_x,
        view.shown[1] + rows.min(strip_rows) + reach_y,
    ];
    let Some([x0, y0, x1, y1]) = work_area(&full, around) else {
        return Some(Vec::new());
    };
    let buffer = (x1 - x0) * (y1 - y0);
    #[allow(clippy::cast_precision_loss)]
    let held = (MAX_LIVE_PIXELS / live).min(MAX_SURFACE_PIXELS) as f64;
    let work = buffer * strips * cost;
    let factor = (held / buffer).min(MAX_GROUP_WORK / work).min(1.0).sqrt();
    let coarse;
    let (view, graphs) = if factor < 1.0 {
        coarse = view.coarser(factor);
        (&coarse, mapped(&content.graphs, &coarse))
    } else {
        (view, full)
    };
    pass.work += work * factor * factor;
    if pass.work > MAX_SCENE_WORK {
        return None;
    }
    let [reach_x, reach_y] = graph_reach(&graphs);
    let mut tiles = Vec::new();
    let mut top = view.shown[1];
    while top < view.shown[3] {
        let strip = [
            view.shown[0],
            top,
            view.shown[2],
            (top + strip_rows).min(view.shown[3]),
        ];
        top = strip[3];
        let around = [
            strip[0] - reach_x,
            strip[1] - reach_y,
            strip[2] + reach_x,
            strip[3] + reach_y,
        ];
        let (Some(area), Some(part)) = (work_area(&graphs, around), work_area(&graphs, strip))
        else {
            continue;
        };
        pass.nested += 1;
        let pixels = filter_area(content, &graphs, view, area, pass);
        pass.nested -= 1;
        let pixels = pixels?;
        tiles.push((view.place(part)?, Arc::new(crop(&pixels, area, part)?)));
    }
    Some(tiles)
}

/// `graphs` in the filter pixels of `view`.
fn mapped(graphs: &[SvgFilterGraph], view: &View) -> Vec<SvgFilterGraph> {
    graphs
        .iter()
        .map(|graph| graph.mapped(view.resolution, view.offset))
        .collect()
}

/// The pixel operations one primitive pipeline takes per pixel.
fn cost_per_pixel(graph: &SvgFilterGraph) -> f64 {
    let primitives: f64 = graph
        .primitives
        .iter()
        .map(|primitive| match &primitive.kind {
            SvgFilterKind::ConvolveMatrix {
                order_x, order_y, ..
            } =>
            {
                #[allow(clippy::cast_precision_loss)]
                (order_x.saturating_mul(*order_y) as f64)
            }
            SvgFilterKind::Turbulence { octaves, .. } => 8.0 * f64::from((*octaves).min(24)),
            SvgFilterKind::GaussianBlur { .. } | SvgFilterKind::DropShadow { .. } => 8.0,
            SvgFilterKind::Morphology { .. } => 4.0,
            _ => 1.0,
        })
        .sum();
    primitives + 1.0
}

/// The part of `pixels`, which cover `area`, that covers `part`.
fn crop(pixels: &Image, area: WorkArea, part: WorkArea) -> Option<Image> {
    let (width, height) = area_size(part)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (left, top) = ((part[0] - area[0]) as usize, (part[1] - area[1]) as usize);
    let stride = pixels.width as usize * 4;
    let mut out = Vec::new();
    out.try_reserve_exact(pixel_byte_len(width, height).ok()?)
        .ok()?;
    for row in top..top + height as usize {
        let start = row * stride + left * 4;
        out.extend_from_slice(pixels.pixels.get(start..start + width as usize * 4)?);
    }
    Image::new(width, height, out).ok()
}

/// Rasterizes `kinds` into the buffer covering `area` of `view`.
fn rasterize_view(
    kinds: &[DisplayItemKind],
    view: &View,
    area: WorkArea,
    pass: &mut FilterPass,
) -> Option<Image> {
    let (width, height) = area_size(area)?;
    #[allow(clippy::cast_possible_truncation)]
    let (scale, x, y) = (
        view.resolution as f32,
        (view.offset[0] - area[0]) as f32,
        (view.offset[1] - area[1]) as f32,
    );
    let transform = AffineTransform::new(scale, 0.0, 0.0, scale, x, y).ok()?;
    let scene = std::mem::replace(&mut pass.scene, [f64::from(width), f64::from(height)]);
    let commands = crate::lower::lower_kinds(kinds, transform, pass);
    pass.scene = scene;
    let scene = DisplayScene::new(width, height, LinearColor::TRANSPARENT, commands.ok()?).ok()?;
    CpuRasterizer::new().rasterize(&scene).ok()
}

/// Runs the graphs over the content in `area`.
fn filter_area(
    content: &FilteredContent,
    graphs: &[SvgFilterGraph],
    view: &View,
    area: WorkArea,
    pass: &mut FilterPass,
) -> Option<Image> {
    let (width, height) = area_size(area)?;
    let origin = [area[0], area[1]];
    let source = rasterize_view(&content.layers, view, area, pass)?;
    let mut buffer = Buffer::from_image(&source, false);
    for (graph, drawn) in graphs.iter().zip(&content.pictures) {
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
        let pictures = drawn
            .iter()
            .map(|kinds| match kinds {
                Some(kinds) => rasterize_view(kinds, view, area, pass)
                    .map(|image| Some(Buffer::from_image(&image, ctx.linear))),
                None => Some(None),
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

/// One working buffer: straight (non-premultiplied) RGBA in the filter color
/// space, row-major over the filter region.
#[derive(Clone)]
struct Buffer {
    px: Vec<[f32; 4]>,
    /// The subregion the producing primitive was clipped to, in buffer-local
    /// pixels, used by `feTile` (Filter Effects 1 §9.17).
    tile_rect: Option<[usize; 4]>,
}

impl Buffer {
    /// The pixels of `image`, converted into the filter color space when
    /// `linear`.
    fn from_image(image: &Image, linear: bool) -> Self {
        let px = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                let [r, g, b, a] = px.map(|channel| f32::from(channel) / 255.0);
                [
                    decode_channel(r, linear),
                    decode_channel(g, linear),
                    decode_channel(b, linear),
                    a,
                ]
            })
            .collect();
        Self {
            px,
            tile_rect: None,
        }
    }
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

/// The buffer a filter runs in: `[x0, y0, x1, y1]` in filter pixels.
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
    use crate::display::{DisplayItem, DisplayList};
    use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

    fn flood_green_over_red(width: f64, height: f64) -> Result<FilteredContent, String> {
        let rect =
            Rect::new(0.0, 0.0, width as f32, height as f32).map_err(|err| err.to_string())?;
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0).map_err(|err| err.to_string())?;
        Ok(FilteredContent {
            layers: vec![DisplayItemKind::SolidRect { rect, color: red }],
            pictures: vec![vec![None]],
            graphs: vec![SvgFilterGraph {
                region: [0.0, 0.0, width, height],
                primitives: vec![SvgFilterPrimitive {
                    kind: SvgFilterKind::Flood {
                        color: Rgba::new(0.0, 0.5, 0.0, 1.0),
                    },
                    subregion: None,
                    input: SvgFilterInput::SourceGraphic,
                    input2: SvgFilterInput::SourceGraphic,
                }],
                linear_rgb: false,
            }],
            origin: [0.0, 0.0],
            shown: [0.0, 0.0, width, height],
            opacity: 1.0,
            depth: 0,
            cache: Mutex::new(None),
        })
    }

    fn bare_red(commands: &[DisplayCommand]) -> bool {
        matches!(
            commands,
            [DisplayCommand::SolidRect { color, .. }] if color.r > 0.99 && color.g < 0.01
        )
    }

    #[test]
    fn filtered_items_past_the_retained_pixel_limit_draw_unfiltered() -> Result<(), String> {
        let content = Arc::new(flood_green_over_red(512.0, 512.0)?);
        let trees = crate::display::PaintPropertyTrees::new();
        let list = |count| DisplayList {
            items: (0..count)
                .map(|_| DisplayItem {
                    node: ae_base::NodeSlot::new(0, 0),
                    kind: DisplayItemKind::Filtered(Arc::clone(&content)),
                    transform: TransformNodeId::ROOT,
                    clip: None,
                    effect: EffectNodeId::ROOT,
                    scroll: ScrollNodeId::ROOT,
                })
                .collect(),
        };
        // 256 tiles of 512x512 pixels equal the retained-pixel floor; the next
        // one passes it and draws its content bare.
        let below = crate::lower::lower_display_list(
            512,
            512,
            LinearColor::TRANSPARENT,
            &list(256),
            &trees,
        )
        .map_err(|err| err.to_string())?;
        assert_eq!(below.commands.len(), 256);
        assert!(
            below
                .commands
                .iter()
                .all(|command| matches!(command, DisplayCommand::Image { .. }))
        );
        let past = crate::lower::lower_display_list(
            512,
            512,
            LinearColor::TRANSPARENT,
            &list(257),
            &trees,
        )
        .map_err(|err| err.to_string())?;
        assert_eq!(past.commands.len(), 257);
        let images = past
            .commands
            .iter()
            .filter(|command| matches!(command, DisplayCommand::Image { .. }))
            .count();
        assert_eq!(images, 256);
        assert!(
            bare_red(&past.commands[256..]),
            "{:?}",
            past.commands.last()
        );
        Ok(())
    }

    /// A filtered item whose declared convolution order charges 1,000,001
    /// work units per pixel. A pre-rasterized picture entry skips evaluating
    /// the kernel, so the scene work limit is crossed cheaply while the normal
    /// lowering accounting runs.
    fn costly_work_over_red(width: f64, height: f64) -> Result<FilteredContent, String> {
        let rect =
            Rect::new(0.0, 0.0, width as f32, height as f32).map_err(|err| err.to_string())?;
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0).map_err(|err| err.to_string())?;
        Ok(FilteredContent {
            layers: vec![DisplayItemKind::SolidRect { rect, color: red }],
            pictures: vec![vec![Some(Vec::new())]],
            graphs: vec![SvgFilterGraph {
                region: [0.0, 0.0, width, height],
                primitives: vec![SvgFilterPrimitive {
                    kind: SvgFilterKind::ConvolveMatrix {
                        order_x: 1_000_000,
                        order_y: 1,
                        kernel: Vec::new(),
                        divisor: 1.0,
                        bias: 0.0,
                        preserve_alpha: false,
                    },
                    subregion: None,
                    input: SvgFilterInput::SourceGraphic,
                    input2: SvgFilterInput::SourceGraphic,
                }],
                linear_rgb: false,
            }],
            origin: [0.0, 0.0],
            shown: [0.0, 0.0, width, height],
            opacity: 1.0,
            depth: 0,
            cache: Mutex::new(None),
        })
    }

    #[test]
    fn filters_accumulating_past_the_scene_work_limit_draw_unfiltered() -> Result<(), String> {
        let trees = crate::display::PaintPropertyTrees::new();
        // 64 pixels x 1,000,001 work units = 64,000,064 per item. 67 items stay
        // below the 2^32 scene limit; the 68th crosses it and draws bare.
        let list = DisplayList {
            items: (0..68)
                .map(|_| {
                    Ok(DisplayItem {
                        node: ae_base::NodeSlot::new(0, 0),
                        kind: DisplayItemKind::Filtered(Arc::new(costly_work_over_red(8.0, 8.0)?)),
                        transform: TransformNodeId::ROOT,
                        clip: None,
                        effect: EffectNodeId::ROOT,
                        scroll: ScrollNodeId::ROOT,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
        };
        let scene = crate::lower::lower_display_list(8, 8, LinearColor::TRANSPARENT, &list, &trees)
            .map_err(|err| err.to_string())?;
        assert_eq!(scene.commands.len(), 68);
        let images = scene
            .commands
            .iter()
            .filter(|command| matches!(command, DisplayCommand::Image { .. }))
            .count();
        assert_eq!(images, 67, "the 68th item must fall back");
        assert!(
            bare_red(&scene.commands[67..]),
            "{:?}",
            scene.commands.last()
        );
        Ok(())
    }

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
