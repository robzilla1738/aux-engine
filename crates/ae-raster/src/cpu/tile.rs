//! Tiled, multi-threaded fast CPU rasterizer with runtime-dispatched SIMD,
//! exact analytic edge coverage, and compact intermediate pixel formats.
//!
//! Scenes without cross-tile reads (`EndLayer` blur or `BackdropFilter`) stream
//! strictly inside `tile_size × tile_size` thread-local buffers so peak working
//! memory scales with `threads × tile_size²` rather than full canvas `16 B/px`.
//! Scenes containing cross-tile effects fall back seamlessly per region while
//! storing retained surfaces in the requested [`PixelFormat`].
//!
//! [`super::CpuRasterizer`] remains the untouched 8×8 scalar reference oracle.

use std::sync::Mutex;

use super::analytic::{AnalyticScratch, FixedPath, visit_analytic_rows};
use super::filter::rasterize_backdrop_in_stack;
use super::format::{CompactSurface, PixelFormat, quantize_span_rgba8};
use super::glyph::rasterize_glyph_run;
use super::image::rasterize_image;
use super::layer::{
    LayerSurface, PixelBounds, command_pixel_bounds, composite_alpha_mask, composite_clip_layer,
    composite_top_layer, compute_layer_bounds, current_frame, transparent,
};
use super::path::{axis_coverage, rasterize_path};
use super::projected::{self, Occlusion, Projected};
use super::simd::{SimdBackend, blend_uniform_srgb_cov_row, blend_uniform_srgb_row};
use super::{
    REFERENCE_FLATTEN_TOLERANCE, SrgbBlender, SrgbSpriteSurface, draw_command,
    draw_linear_gradient_rect, sample_multi_gradient,
};
use crate::RasterError;
use crate::color::{
    LinearColor, PremulLinearColor, SRGB_LUT_LEN, srgb_decode_lut, srgb_encode_sqrt_lut,
    srgb_quantize_tables,
};
use crate::decoration::{LineGeometry, LinePaint};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment, Path};
use crate::scene::{DisplayCommand, DisplayScene, Image, LayerFilter, pixel_byte_len};

/// Default square tile edge in device pixels (`64×64` fits L1/L2 cache).
pub const DEFAULT_TILE_SIZE: u32 = 64;

/// Configuration for [`FastCpuRasterizer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FastRasterOptions {
    /// Tile edge length in pixels (`16..=512`, default `64`).
    pub tile_size: u32,
    /// Worker thread count (`0` selects `std::thread::available_parallelism()`).
    pub threads: usize,
    /// Intermediate / retained compact pixel format (default [`PixelFormat::RgbaF16`]).
    pub format: PixelFormat,
    /// Runtime-selected SIMD profile (default [`SimdBackend::detect`]).
    pub simd: SimdBackend,
    /// Use exact signed-area analytic path AA instead of 8×8 supersampling.
    pub analytic_aa: bool,
}

impl Default for FastRasterOptions {
    fn default() -> Self {
        Self {
            tile_size: DEFAULT_TILE_SIZE,
            threads: 0,
            format: PixelFormat::RgbaF16,
            simd: SimdBackend::detect(),
            analytic_aa: true,
        }
    }
}

impl FastRasterOptions {
    fn resolved_threads(self) -> usize {
        if self.threads > 0 {
            self.threads
        } else {
            std::thread::available_parallelism().map_or(1, usize::from)
        }
    }

    fn validate(self) -> Result<(), RasterError> {
        if !(16..=512).contains(&self.tile_size) {
            return Err(RasterError::Validation(format!(
                "tile_size must be in 16..=512, got {}",
                self.tile_size
            )));
        }
        Ok(())
    }
}

/// Fast tiled CPU rasterizer keeping [`super::CpuRasterizer`] as the oracle.
#[derive(Debug, Clone, Copy, Default)]
pub struct FastCpuRasterizer {
    options: FastRasterOptions,
}

impl FastCpuRasterizer {
    /// Creates a rasterizer with default options (`64×64` tiles, auto threads,
    /// `RgbaF16` compact format, runtime-detected SIMD, analytic AA).
    #[must_use]
    pub fn new() -> Self {
        Self {
            options: FastRasterOptions::default(),
        }
    }

    /// Creates a rasterizer with explicit options.
    #[must_use]
    pub const fn with_options(options: FastRasterOptions) -> Self {
        Self { options }
    }

    /// Returns the configured options.
    #[must_use]
    pub const fn options(&self) -> FastRasterOptions {
        self.options
    }

    /// Rasterizes `scene` directly into a straight-alpha sRGB RGBA8 [`Image`].
    ///
    /// # Errors
    /// Returns [`RasterError`] on invalid options, scene geometry, or overflow.
    pub fn rasterize(&self, scene: &DisplayScene) -> Result<Image, RasterError> {
        self.options.validate()?;
        scene.validate()?;
        let byte_len = pixel_byte_len(scene.width, scene.height)?;
        if has_cross_tile_effect(&scene.commands) {
            let surface = self.render_whole(scene)?;
            let mut pixels = vec![0_u8; byte_len];
            let tables = srgb_quantize_tables();
            quantize_span_rgba8(&surface.pixels, &mut pixels, tables);
            return Image::new(scene.width, scene.height, pixels);
        }

        let prepared = PreparedScene::new(scene, self.options)?;
        let mut pixels = vec![0_u8; byte_len];
        let tile_size = self.options.tile_size;
        let row_stride = (scene.width as usize) * 4;
        let threads = prepared.worker_count(self.options);
        let opts = self.options;
        let tables = srgb_quantize_tables();
        let enc_lut = srgb_encode_sqrt_lut();
        let dec_lut = srgb_decode_lut();

        let bands: Vec<(u32, &mut [u8])> = pixels
            .chunks_mut((tile_size as usize) * row_stride)
            .enumerate()
            .map(|(ty, band)| (u32::try_from(ty).unwrap_or(0), band))
            .collect();

        if threads <= 1 {
            let mut worker = TileWorker::new(tile_size, opts, enc_lut, dec_lut);
            for (ty, band) in bands {
                worker.render_tile_row(&prepared, scene, ty, band, row_stride, tables)?;
            }
        } else {
            let queue = Mutex::new(bands);
            let first_err: Mutex<Option<RasterError>> = Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        let mut worker = TileWorker::new(tile_size, opts, enc_lut, dec_lut);
                        loop {
                            let next = {
                                let Ok(mut guard) = queue.lock() else {
                                    break;
                                };
                                guard.pop()
                            };
                            let Some((ty, band)) = next else {
                                break;
                            };
                            if let Err(err) = worker
                                .render_tile_row(&prepared, scene, ty, band, row_stride, tables)
                            {
                                if let Ok(mut slot) = first_err.lock()
                                    && slot.is_none()
                                {
                                    *slot = Some(err);
                                }
                                break;
                            }
                        }
                    });
                }
            });
            if let Some(err) = first_err.into_inner().ok().flatten() {
                return Err(err);
            }
        }

        Image::new(scene.width, scene.height, pixels)
    }

    /// Rasterizes `scene` into a retained [`CompactSurface`] stored in
    /// `self.options.format` (`Rgba8` 4 B/px, `RgbaF16` 8 B/px, or `RgbaF32` 16 B/px).
    ///
    /// # Errors
    /// Returns [`RasterError`] on invalid options, scene geometry, or overflow.
    pub fn rasterize_compact(&self, scene: &DisplayScene) -> Result<CompactSurface, RasterError> {
        self.options.validate()?;
        scene.validate()?;
        let mut out = CompactSurface::new(scene.width, scene.height, self.options.format)?;
        if has_cross_tile_effect(&scene.commands) {
            let surface = self.render_whole(scene)?;
            for y in 0..scene.height {
                let start = (y as usize) * (scene.width as usize);
                out.write_span(0, y, &surface.pixels[start..start + (scene.width as usize)]);
            }
            return Ok(out);
        }

        let prepared = PreparedScene::new(scene, self.options)?;
        let tile_size = self.options.tile_size;
        let opts = self.options;
        let threads = prepared.worker_count(opts);
        let enc_lut = srgb_encode_sqrt_lut();
        let dec_lut = srgb_decode_lut();
        let width_usize = scene.width as usize;
        let band_pixels = (tile_size as usize) * width_usize;

        let bands: Vec<(u32, CompactBand<'_>)> = match &mut out.buffer {
            super::format::CompactBuffer::Rgba8(v) => v
                .chunks_mut(band_pixels)
                .enumerate()
                .map(|(ty, slice)| (u32::try_from(ty).unwrap_or(0), CompactBand::Rgba8(slice)))
                .collect(),
            super::format::CompactBuffer::RgbaF16(v) => v
                .chunks_mut(band_pixels)
                .enumerate()
                .map(|(ty, slice)| (u32::try_from(ty).unwrap_or(0), CompactBand::RgbaF16(slice)))
                .collect(),
            super::format::CompactBuffer::RgbaF32(v) => v
                .chunks_mut(band_pixels)
                .enumerate()
                .map(|(ty, slice)| (u32::try_from(ty).unwrap_or(0), CompactBand::RgbaF32(slice)))
                .collect(),
        };

        if threads <= 1 {
            let mut worker = TileWorker::new(tile_size, opts, enc_lut, dec_lut);
            for (ty, band) in bands {
                worker.render_tile_row_compact(&prepared, scene, ty, band, width_usize)?;
            }
        } else {
            let queue = Mutex::new(bands);
            let first_err: Mutex<Option<RasterError>> = Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| {
                        let mut worker = TileWorker::new(tile_size, opts, enc_lut, dec_lut);
                        loop {
                            let next = {
                                let Ok(mut guard) = queue.lock() else {
                                    break;
                                };
                                guard.pop()
                            };
                            let Some((ty, band)) = next else {
                                break;
                            };
                            if let Err(err) = worker.render_tile_row_compact(
                                &prepared,
                                scene,
                                ty,
                                band,
                                width_usize,
                            ) {
                                if let Ok(mut slot) = first_err.lock()
                                    && slot.is_none()
                                {
                                    *slot = Some(err);
                                }
                                break;
                            }
                        }
                    });
                }
            });
            if let Some(err) = first_err.into_inner().ok().flatten() {
                return Err(err);
            }
        }
        Ok(out)
    }

    /// Rasterizes `scene` into an [`SrgbSpriteSurface`] whose pixels quantize to
    /// exactly what [`Self::rasterize`] returns for the same scene.
    ///
    /// # Errors
    /// Returns [`RasterError`] on invalid options, scene geometry, or overflow.
    pub fn rasterize_sprite_surface(
        &self,
        scene: &DisplayScene,
    ) -> Result<SrgbSpriteSurface, RasterError> {
        let exact = Self::with_options(FastRasterOptions {
            format: PixelFormat::RgbaF32,
            ..self.options
        });
        let super::format::CompactBuffer::RgbaF32(pixels) = exact.rasterize_compact(scene)?.buffer
        else {
            return Err(RasterError::Validation(
                "sprite surface needs a binary32 buffer".into(),
            ));
        };
        Ok(SrgbSpriteSurface::from_premul(
            scene.width,
            scene.height,
            &pixels,
        ))
    }

    /// Draws every command onto one surface the size of the scene.
    ///
    /// Blurs, drop shadows, and backdrop filters read pixels outside a tile, so a
    /// scene that has one cannot be tiled. It still goes through the tile worker:
    /// edges must get the same analytic coverage with and without an effect on the
    /// page, or a partial repaint would not match the full frame around it.
    fn render_whole(&self, scene: &DisplayScene) -> Result<LayerSurface, RasterError> {
        let prepared = PreparedScene::whole(scene, self.options.analytic_aa)?;
        let mut worker = TileWorker::new(
            DEFAULT_TILE_SIZE,
            self.options,
            srgb_encode_sqrt_lut(),
            srgb_decode_lut(),
        );
        worker.render_one_tile(
            &prepared,
            scene,
            0,
            0,
            PixelBounds {
                x0: 0,
                y0: 0,
                x1: scene.width,
                y1: scene.height,
            },
        )
    }
}

/// Scenes of at most this many tiles draw on the calling thread, because starting
/// workers costs more than a caret blink or a hover repaint does.
const INLINE_TILES: usize = 4;

enum CompactBand<'a> {
    Rgba8(&'a mut [super::format::Rgba8Premul]),
    RgbaF16(&'a mut [super::format::RgbaF16]),
    RgbaF32(&'a mut [PremulLinearColor]),
}

fn has_cross_tile_effect(commands: &[DisplayCommand]) -> bool {
    commands.iter().any(|cmd| match cmd {
        DisplayCommand::BackdropFilter { .. } => true,
        DisplayCommand::EndLayer { filter, .. } | DisplayCommand::EndBlendLayer { filter, .. } => {
            matches!(
                filter,
                LayerFilter::Blur { .. } | LayerFilter::DropShadow { .. }
            )
        }
        DisplayCommand::SolidRect { .. }
        | DisplayCommand::TextLines { .. }
        | DisplayCommand::LinearGradientRect { .. }
        | DisplayCommand::FillPath { .. }
        | DisplayCommand::FillGradient { .. }
        | DisplayCommand::GlyphRun { .. }
        | DisplayCommand::Image { .. }
        | DisplayCommand::RepeatedImage { .. }
        | DisplayCommand::ProjectedImage { .. }
        | DisplayCommand::BeginLayer
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::EndClipLayer { .. }
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => false,
    })
}

/// A path flattened once per scene for the selected anti-aliasing.
enum FlatPath {
    Analytic(FixedPath),
    Supersampled(Vec<LineSegment>),
}

impl FlatPath {
    fn new(path: &Path, analytic_aa: bool) -> Result<Self, RasterError> {
        Ok(if analytic_aa {
            Self::Analytic(FixedPath::flatten(path, REFERENCE_FLATTEN_TOLERANCE)?)
        } else {
            Self::Supersampled(path.flatten(REFERENCE_FLATTEN_TOLERANCE)?)
        })
    }

    fn pixel_bounds(&self, clip: Option<Rect>, width: u32, height: u32) -> Option<PixelBounds> {
        match self {
            Self::Analytic(path) => path.pixel_bounds(clip, width, height),
            Self::Supersampled(segments) => segments_pixel_bounds(segments, clip, width, height),
        }
    }
}

struct PreparedScene {
    tile_cols: usize,
    tile_rows: usize,
    /// Pre-flattened paths keyed by command index.
    flattened: Vec<Option<FlatPath>>,
    /// Command indices active inside each tile (`ty * tile_cols + tx`), in paint order.
    tile_bins: Vec<Vec<usize>>,
    /// Effect-padded bounds per `Begin*` command when the scene is one surface.
    /// Empty for a tiled scene, whose layers are as large as their tile.
    layer_bounds: Vec<Option<PixelBounds>>,
    /// Which projected images hide all they cover, by command index.
    opaque: Vec<bool>,
}

impl PreparedScene {
    /// Prepares `scene` as a single surface that runs every command.
    fn whole(scene: &DisplayScene, analytic_aa: bool) -> Result<Self, RasterError> {
        let layer_bounds = compute_layer_bounds(&scene.commands, scene.width, scene.height)?;
        let mut flattened: Vec<Option<FlatPath>> = Vec::new();
        flattened.resize_with(scene.commands.len(), || None);
        for (slot, command) in flattened.iter_mut().zip(&scene.commands) {
            if let DisplayCommand::FillPath { path, .. }
            | DisplayCommand::FillGradient { path, .. } = command
            {
                *slot = Some(FlatPath::new(path, analytic_aa)?);
            }
        }
        Ok(Self {
            tile_cols: 1,
            tile_rows: 1,
            flattened,
            tile_bins: vec![(0..scene.commands.len()).collect()],
            layer_bounds,
            opaque: projected::opaque_commands(&scene.commands),
        })
    }

    fn worker_count(&self, options: FastRasterOptions) -> usize {
        if self.tile_cols * self.tile_rows <= INLINE_TILES {
            1
        } else {
            options.resolved_threads().min(self.tile_rows)
        }
    }

    fn new(scene: &DisplayScene, options: FastRasterOptions) -> Result<Self, RasterError> {
        let tile_size = options.tile_size;
        let _layer_bounds = compute_layer_bounds(&scene.commands, scene.width, scene.height)?;
        let tile_cols = scene.width.div_ceil(tile_size) as usize;
        let tile_rows = scene.height.div_ceil(tile_size) as usize;
        let mut flattened: Vec<Option<FlatPath>> = Vec::new();
        flattened.resize_with(scene.commands.len(), || None);
        let mut tile_bins: Vec<Vec<usize>> = vec![Vec::new(); tile_cols * tile_rows];
        let mut open_layer_stack: Vec<usize> = Vec::new();
        let mut open_layer_bounds: Vec<Option<PixelBounds>> = Vec::new();

        for (idx, cmd) in scene.commands.iter().enumerate() {
            match cmd {
                DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask => {
                    open_layer_stack.push(idx);
                    open_layer_bounds.push(None);
                }
                DisplayCommand::EndLayer { .. }
                | DisplayCommand::EndBlendLayer { .. }
                | DisplayCommand::EndClipLayer { .. }
                | DisplayCommand::EndAlphaMask => {
                    let begin_idx = open_layer_stack.pop().unwrap_or(0);
                    let mut group_bounds = open_layer_bounds.pop().flatten();
                    if matches!(cmd, DisplayCommand::EndAlphaMask) {
                        // Alpha masks zero out target pixels outside the mask too.
                        group_bounds = Some(PixelBounds {
                            x0: 0,
                            y0: 0,
                            x1: scene.width,
                            y1: scene.height,
                        });
                    } else if let DisplayCommand::EndClipLayer { path, clip, .. } = cmd {
                        let segs = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
                        if let Some(cb) =
                            segments_pixel_bounds(&segs, *clip, scene.width, scene.height)
                        {
                            group_bounds = group_bounds.and_then(|gb| gb.intersection(cb));
                        }
                    }
                    // If nested inside an outer layer, keep outer layer aware of all commands.
                    if !open_layer_stack.is_empty() {
                        if let Some(outer) = open_layer_bounds.last_mut() {
                            *outer = union_opt(*outer, group_bounds);
                        }
                        continue;
                    }
                    // Bin the whole balanced layer block into every tile its bounds touch.
                    if let Some(gb) = group_bounds {
                        bin_range_into_tiles(
                            &mut tile_bins,
                            tile_cols,
                            tile_rows,
                            tile_size,
                            gb,
                            begin_idx..=idx,
                        );
                    }
                }
                _ => {
                    let (bounds, flat) = drawn_bounds(cmd, scene, options.analytic_aa)?;
                    flattened[idx] = flat;
                    if let Some(top) = open_layer_bounds.last_mut() {
                        *top = union_opt(*top, bounds);
                    } else if let Some(b) = bounds {
                        bin_range_into_tiles(
                            &mut tile_bins,
                            tile_cols,
                            tile_rows,
                            tile_size,
                            b,
                            idx..=idx,
                        );
                    }
                }
            }
        }

        Ok(Self {
            tile_cols,
            tile_rows,
            flattened,
            tile_bins,
            layer_bounds: Vec::new(),
            opaque: projected::opaque_commands(&scene.commands),
        })
    }
}

/// Pixels a drawing command can touch, and its path flattened for drawing.
fn drawn_bounds(
    command: &DisplayCommand,
    scene: &DisplayScene,
    analytic_aa: bool,
) -> Result<(Option<PixelBounds>, Option<FlatPath>), RasterError> {
    let (width, height) = (scene.width, scene.height);
    Ok(match command {
        DisplayCommand::SolidRect { rect, color, clip } if color.a > 0.0 => {
            (snapped_rect_bounds(*rect, *clip, width, height), None)
        }
        DisplayCommand::LinearGradientRect { rect, clip, .. } => {
            (snapped_rect_bounds(*rect, *clip, width, height), None)
        }
        DisplayCommand::FillPath {
            path, color, clip, ..
        } if color.a > 0.0 => {
            let flat = FlatPath::new(path, analytic_aa)?;
            (flat.pixel_bounds(*clip, width, height), Some(flat))
        }
        DisplayCommand::FillGradient { path, clip, .. } => {
            let flat = FlatPath::new(path, analytic_aa)?;
            (flat.pixel_bounds(*clip, width, height), Some(flat))
        }
        other => (command_pixel_bounds(other, width, height)?.0, None),
    })
}

fn union_opt(a: Option<PixelBounds>, b: Option<PixelBounds>) -> Option<PixelBounds> {
    match (a, b) {
        (Some(x), Some(y)) => Some(PixelBounds {
            x0: x.x0.min(y.x0),
            y0: x.y0.min(y.y0),
            x1: x.x1.max(y.x1),
            y1: x.y1.max(y.y1),
        }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn snapped_rect_bounds(
    rect: Rect,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    if rect.is_empty() {
        return None;
    }
    let snapped = rect.pixel_snap();
    let effective = match clip {
        Some(c) => snapped.intersection(c)?,
        None => snapped,
    };
    let (x0, y0, x1, y1) = effective.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

fn segments_pixel_bounds(
    segments: &[LineSegment],
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Option<PixelBounds> {
    if segments.is_empty() {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for seg in segments {
        min_x = min_x.min(seg.from.x).min(seg.to.x);
        min_y = min_y.min(seg.from.y).min(seg.to.y);
        max_x = max_x.max(seg.from.x).max(seg.to.x);
        max_y = max_y.max(seg.from.y).max(seg.to.y);
    }
    let mut bounds = Rect {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    };
    if let Some(c) = clip {
        bounds = bounds.intersection(c)?;
    }
    let (x0, y0, x1, y1) = bounds.pixel_bounds(width, height)?;
    PixelBounds::new(x0, y0, x1, y1)
}

/// Whether no path shares a pixel with the next, for paths in line order.
fn pieces_apart(paths: &[Path]) -> bool {
    paths.windows(2).all(
        |pair| match (pair[0].control_bounds(), pair[1].control_bounds()) {
            (Some(a), Some(b)) => {
                a.x1.ceil() <= b.x0.floor()
                    || b.x1.ceil() <= a.x0.floor()
                    || a.y1.ceil() <= b.y0.floor()
                    || b.y1.ceil() <= a.y0.floor()
            }
            _ => true,
        },
    )
}

fn bin_range_into_tiles(
    tile_bins: &mut [Vec<usize>],
    tile_cols: usize,
    tile_rows: usize,
    tile_size: u32,
    bounds: PixelBounds,
    range: std::ops::RangeInclusive<usize>,
) {
    let tx0 = (bounds.x0 / tile_size) as usize;
    let ty0 = (bounds.y0 / tile_size) as usize;
    let tx1 = (bounds.x1.saturating_sub(1) / tile_size) as usize;
    let ty1 = (bounds.y1.saturating_sub(1) / tile_size) as usize;
    for ty in ty0..=ty1.min(tile_rows.saturating_sub(1)) {
        for tx in tx0..=tx1.min(tile_cols.saturating_sub(1)) {
            let bin = &mut tile_bins[ty * tile_cols + tx];
            bin.extend(range.clone());
        }
    }
}

struct TileWorker<'a> {
    tile_size: u32,
    opts: FastRasterOptions,
    enc_lut: &'a [f32; SRGB_LUT_LEN],
    dec_lut: &'a [f32; SRGB_LUT_LEN],
    scratch: AnalyticScratch,
    blender: SrgbBlender,
    reusable_tile: Vec<PremulLinearColor>,
    occlusion: Occlusion,
    /// The row a repeated decoration layer started from.
    row_before: Vec<PremulLinearColor>,
}

impl<'a> TileWorker<'a> {
    fn new(
        tile_size: u32,
        opts: FastRasterOptions,
        enc_lut: &'a [f32; SRGB_LUT_LEN],
        dec_lut: &'a [f32; SRGB_LUT_LEN],
    ) -> Self {
        let cap = (tile_size as usize) * (tile_size as usize);
        Self {
            tile_size,
            opts,
            enc_lut,
            dec_lut,
            scratch: AnalyticScratch::default(),
            blender: SrgbBlender::new(),
            occlusion: Occlusion::default(),
            reusable_tile: Vec::with_capacity(cap),
            row_before: Vec::new(),
        }
    }

    fn render_tile_row(
        &mut self,
        prepared: &PreparedScene,
        scene: &DisplayScene,
        ty: u32,
        band: &mut [u8],
        row_stride: usize,
        tables: &crate::color::SrgbQuantizeTables,
    ) -> Result<(), RasterError> {
        let oy = ty * self.tile_size;
        let th = (scene.height - oy).min(self.tile_size);
        let ty_usize = ty as usize;
        for tx in 0..prepared.tile_cols {
            let tx_u32 = u32::try_from(tx).unwrap_or(0);
            let ox = tx_u32 * self.tile_size;
            let tw = (scene.width - ox).min(self.tile_size);
            let tile = self.render_one_tile(
                prepared,
                scene,
                tx,
                ty_usize,
                PixelBounds {
                    x0: ox,
                    y0: oy,
                    x1: ox + tw,
                    y1: oy + th,
                },
            )?;
            let tile_w = tw as usize;
            let x_byte = (ox as usize) * 4;
            for row in 0..(th as usize) {
                let src_start = row * tile_w;
                let dst_start = row * row_stride + x_byte;
                quantize_span_rgba8(
                    &tile.pixels[src_start..src_start + tile_w],
                    &mut band[dst_start..dst_start + tile_w * 4],
                    tables,
                );
            }
            self.reusable_tile = tile.pixels;
        }
        Ok(())
    }

    fn render_tile_row_compact(
        &mut self,
        prepared: &PreparedScene,
        scene: &DisplayScene,
        ty: u32,
        mut band: CompactBand<'_>,
        row_stride_px: usize,
    ) -> Result<(), RasterError> {
        let oy = ty * self.tile_size;
        let th = (scene.height - oy).min(self.tile_size);
        let ty_usize = ty as usize;
        for tx in 0..prepared.tile_cols {
            let tx_u32 = u32::try_from(tx).unwrap_or(0);
            let ox = tx_u32 * self.tile_size;
            let tw = (scene.width - ox).min(self.tile_size);
            let tile = self.render_one_tile(
                prepared,
                scene,
                tx,
                ty_usize,
                PixelBounds {
                    x0: ox,
                    y0: oy,
                    x1: ox + tw,
                    y1: oy + th,
                },
            )?;
            let tile_w = tw as usize;
            let x_px = ox as usize;
            for row in 0..(th as usize) {
                let src = &tile.pixels[row * tile_w..(row + 1) * tile_w];
                let dst_start = row * row_stride_px + x_px;
                match &mut band {
                    CompactBand::Rgba8(slice) => {
                        for (dst, &px) in slice[dst_start..dst_start + tile_w].iter_mut().zip(src) {
                            *dst = super::format::Rgba8Premul::from_premul(px, self.enc_lut);
                        }
                    }
                    CompactBand::RgbaF16(slice) => {
                        for (dst, &px) in slice[dst_start..dst_start + tile_w].iter_mut().zip(src) {
                            *dst = super::format::RgbaF16::from_premul(px);
                        }
                    }
                    CompactBand::RgbaF32(slice) => {
                        slice[dst_start..dst_start + tile_w].copy_from_slice(src);
                    }
                }
            }
            self.reusable_tile = tile.pixels;
        }
        Ok(())
    }

    /// A tile filled with the background, in the buffer of the last one.
    fn tile_surface(&mut self, bounds: PixelBounds, background: LinearColor) -> LayerSurface {
        let (width, height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
        let mut pixels = std::mem::take(&mut self.reusable_tile);
        pixels.clear();
        pixels.resize(
            (width as usize) * (height as usize),
            PremulLinearColor::from_straight(background),
        );
        LayerSurface {
            ox: bounds.x0,
            oy: bounds.y0,
            width,
            height,
            pixels,
        }
    }

    fn render_one_tile(
        &mut self,
        prepared: &PreparedScene,
        scene: &DisplayScene,
        tx: usize,
        ty: usize,
        bounds: PixelBounds,
    ) -> Result<LayerSurface, RasterError> {
        let root = self.tile_surface(bounds, scene.background);
        let mut stack = vec![root];
        let mut bin = prepared.tile_bins[ty * prepared.tile_cols + tx]
            .iter()
            .copied()
            .peekable();
        while let Some(cmd_idx) = bin.next() {
            let cmd = &scene.commands[cmd_idx];
            match cmd {
                DisplayCommand::BeginLayer
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::BeginAlphaMask => {
                    let layer = prepared
                        .layer_bounds
                        .get(cmd_idx)
                        .copied()
                        .unwrap_or(Some(bounds));
                    stack.push(LayerSurface::new(layer, transparent())?);
                }
                DisplayCommand::EndLayer { opacity, filter } => {
                    self.end_layer(&mut stack, *opacity, *filter, crate::BlendMode::Normal)?;
                }
                DisplayCommand::EndBlendLayer {
                    opacity,
                    filter,
                    blend_mode,
                } => {
                    self.end_layer(&mut stack, *opacity, *filter, *blend_mode)?;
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
                DisplayCommand::BackdropFilter {
                    rect,
                    mask,
                    filters,
                    clip,
                } => {
                    rasterize_backdrop_in_stack(
                        &mut stack,
                        scene.width,
                        scene.height,
                        *rect,
                        mask.as_ref(),
                        filters,
                        *clip,
                    )?;
                }
                DisplayCommand::ProjectedImage { .. } => {
                    self.draw_projected_run(
                        current_frame(&mut stack)?,
                        prepared,
                        scene,
                        cmd_idx,
                        &mut bin,
                    )?;
                }
                drawn => {
                    let frame = current_frame(&mut stack)?;
                    self.draw_tile_command(
                        frame,
                        scene.width,
                        scene.height,
                        drawn,
                        prepared.flattened[cmd_idx].as_ref(),
                    )?;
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
            .ok_or_else(|| RasterError::Validation("tile framebuffer is missing".into()))
    }

    /// Draws the projected image at `first` and those that follow it in the
    /// bin together, so that hidden pixels are never sampled.
    fn draw_projected_run(
        &mut self,
        framebuffer: &mut LayerSurface,
        prepared: &PreparedScene,
        scene: &DisplayScene,
        first: usize,
        bin: &mut std::iter::Peekable<impl Iterator<Item = usize>>,
    ) -> Result<(), RasterError> {
        let mut run = Vec::new();
        let mut next = Some(first);
        while let Some(index) = next {
            if let Some(image) = Projected::of(&scene.commands[index]) {
                run.push((image, prepared.opaque[index]));
            }
            next = bin.next_if(|&index| Projected::of(&scene.commands[index]).is_some());
        }
        projected::draw_run(
            framebuffer,
            scene.width,
            scene.height,
            &run,
            &mut self.blender,
            &mut self.occlusion,
        )
    }

    fn end_layer(
        &mut self,
        stack: &mut Vec<LayerSurface>,
        opacity: f32,
        filter: LayerFilter,
        blend_mode: crate::BlendMode,
    ) -> Result<(), RasterError> {
        composite_top_layer(stack, opacity, filter, blend_mode, &mut self.blender)
    }

    /// Composites each paint over the geometry of one set of decoration lines.
    fn paint_lines(
        &mut self,
        fb: &mut LayerSurface,
        (width, height): (u32, u32),
        geometry: &LineGeometry,
        paints: &[LinePaint],
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        let paths = match geometry {
            LineGeometry::Rects(rects) => {
                for paint in paints {
                    for _ in 0..paint.count {
                        for &rect in rects {
                            draw_solid_rect_fast(
                                fb,
                                width,
                                height,
                                rect,
                                paint.color,
                                clip,
                                self.enc_lut,
                                self.dec_lut,
                                self.opts.simd,
                            );
                        }
                    }
                }
                return Ok(());
            }
            LineGeometry::Paths(paths) => paths,
        };
        // Coverage is computed once and reused for every paint where the order
        // of pieces cannot matter: one layer, or pieces that share no pixel.
        let layered = paints.len() > 1 || paints.iter().any(|paint| paint.count > 1);
        let separable = !layered || pieces_apart(paths);
        let flat = paths
            .iter()
            .map(|path| FlatPath::new(path, self.opts.analytic_aa))
            .collect::<Result<Vec<_>, _>>()?;
        if separable {
            for path in &flat {
                self.fill_line_path(fb, (width, height), path, paints, clip)?;
            }
        } else {
            for paint in paints {
                for _ in 0..paint.count {
                    for path in &flat {
                        let once = LinePaint { count: 1, ..*paint };
                        self.fill_line_path(fb, (width, height), path, &[once], clip)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Fills one path with each paint in turn.
    fn fill_line_path(
        &mut self,
        fb: &mut LayerSurface,
        (width, height): (u32, u32),
        path: &FlatPath,
        paints: &[LinePaint],
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        let backend = self.opts.simd;
        let path = match path {
            FlatPath::Analytic(path) => path,
            FlatPath::Supersampled(segments) => {
                for paint in paints {
                    for _ in 0..paint.count {
                        rasterize_path(
                            fb,
                            width,
                            height,
                            segments,
                            FillRule::NonZero,
                            paint.color,
                            clip,
                            &mut self.blender,
                        )?;
                    }
                }
                return Ok(());
            }
        };
        let origin_x = fb.ox;
        let origin_y = fb.oy;
        let fb_w = fb.width as usize;
        let region = fb.bounds();
        let (enc_lut, dec_lut) = (self.enc_lut, self.dec_lut);
        let before = &mut self.row_before;
        visit_analytic_rows(
            path,
            FillRule::NonZero,
            clip,
            width,
            height,
            region,
            &mut self.scratch,
            |y, x0, cov| {
                let row_start = ((y - origin_y) as usize) * fb_w + ((x0 - origin_x) as usize);
                let row = &mut fb.pixels[row_start..row_start + cov.len()];
                for paint in paints {
                    let premul = PremulLinearColor::from_straight(paint.color);
                    for nth in 0..paint.count {
                        // Once a layer changes nothing, the rest cannot either.
                        let repeats = nth + 1 < paint.count;
                        if repeats {
                            before.clear();
                            before.extend_from_slice(row);
                        }
                        blend_uniform_srgb_cov_row(row, premul, cov, enc_lut, dec_lut, backend);
                        if repeats && before.as_slice() == &row[..] {
                            break;
                        }
                    }
                }
                Ok(())
            },
        )
    }

    #[allow(clippy::too_many_lines)]
    fn draw_tile_command(
        &mut self,
        fb: &mut LayerSurface,
        width: u32,
        height: u32,
        command: &DisplayCommand,
        flat: Option<&FlatPath>,
    ) -> Result<(), RasterError> {
        let backend = self.opts.simd;
        match command {
            DisplayCommand::SolidRect { rect, color, clip } => {
                draw_solid_rect_fast(
                    fb,
                    width,
                    height,
                    *rect,
                    *color,
                    *clip,
                    self.enc_lut,
                    self.dec_lut,
                    backend,
                );
            }
            DisplayCommand::TextLines { lines, span, clip } => {
                let Some(region) = fb.bounds() else {
                    return Ok(());
                };
                lines.draw(span, *clip, region.to_rect(), |geometry, paints| {
                    self.paint_lines(fb, (width, height), geometry, paints, *clip)
                })?;
            }
            DisplayCommand::LinearGradientRect {
                rect,
                gradient,
                clip,
            } => {
                draw_linear_gradient_rect(fb, width, height, *rect, gradient, *clip)?;
            }
            DisplayCommand::FillPath {
                fill_rule,
                color,
                clip,
                ..
            } => {
                if color.a <= 0.0 {
                    return Ok(());
                }
                match flat {
                    None => {}
                    Some(FlatPath::Analytic(path)) => {
                        let premul = PremulLinearColor::from_straight(*color);
                        let origin_x = fb.ox;
                        let origin_y = fb.oy;
                        let fb_w = fb.width as usize;
                        let region = fb.bounds();
                        visit_analytic_rows(
                            path,
                            *fill_rule,
                            *clip,
                            width,
                            height,
                            region,
                            &mut self.scratch,
                            |y, x0, cov| {
                                let row_start =
                                    ((y - origin_y) as usize) * fb_w + ((x0 - origin_x) as usize);
                                blend_uniform_srgb_cov_row(
                                    &mut fb.pixels[row_start..row_start + cov.len()],
                                    premul,
                                    cov,
                                    self.enc_lut,
                                    self.dec_lut,
                                    backend,
                                );
                                Ok(())
                            },
                        )?;
                    }
                    Some(FlatPath::Supersampled(segs)) => {
                        rasterize_path(
                            fb,
                            width,
                            height,
                            segs,
                            *fill_rule,
                            *color,
                            *clip,
                            &mut self.blender,
                        )?;
                    }
                }
            }
            DisplayCommand::FillGradient {
                fill_rule,
                kind,
                stops,
                repeating,
                space,
                clip,
                ..
            } => match flat {
                None => {}
                Some(FlatPath::Analytic(path)) => {
                    let origin_x = fb.ox;
                    let origin_y = fb.oy;
                    let fb_w = fb.width as usize;
                    let region = fb.bounds();
                    visit_analytic_rows(
                        path,
                        *fill_rule,
                        *clip,
                        width,
                        height,
                        region,
                        &mut self.scratch,
                        |y, x0, cov| {
                            let cy = exact_u32_to_f32(y) + 0.5;
                            let row_start =
                                ((y - origin_y) as usize) * fb_w + ((x0 - origin_x) as usize);
                            for (i, &c) in cov.iter().enumerate() {
                                if c <= 0.0 {
                                    continue;
                                }
                                let cx = exact_u32_to_f32(x0 + u32::try_from(i).unwrap_or(0)) + 0.5;
                                let col =
                                    sample_multi_gradient(*kind, stops, *repeating, *space, cx, cy);
                                let dst = &mut fb.pixels[row_start + i];
                                *dst = super::composite_srgb(
                                    PremulLinearColor::from_straight(col).scaled_coverage(c),
                                    *dst,
                                );
                            }
                            Ok(())
                        },
                    )?;
                }
                Some(FlatPath::Supersampled(_)) => {
                    draw_command(fb, width, height, command, &mut self.blender)?;
                }
            },
            DisplayCommand::GlyphRun {
                glyphs,
                color,
                clip,
            } => {
                rasterize_glyph_run(fb, width, height, glyphs, *color, *clip, &mut self.blender)?;
            }
            DisplayCommand::Image {
                rect,
                image,
                opacity,
                clip,
            } => {
                rasterize_image(
                    fb,
                    width,
                    height,
                    *rect,
                    None,
                    image,
                    *opacity,
                    *clip,
                    &mut self.blender,
                )?;
            }
            DisplayCommand::RepeatedImage {
                rect,
                tile,
                image,
                opacity,
                clip,
            } => {
                rasterize_image(
                    fb,
                    width,
                    height,
                    *rect,
                    Some(*tile),
                    image,
                    *opacity,
                    *clip,
                    &mut self.blender,
                )?;
            }
            DisplayCommand::BackdropFilter { .. }
            | DisplayCommand::ProjectedImage { .. }
            | DisplayCommand::BeginLayer
            | DisplayCommand::EndLayer { .. }
            | DisplayCommand::EndBlendLayer { .. }
            | DisplayCommand::BeginClipLayer
            | DisplayCommand::EndClipLayer { .. }
            | DisplayCommand::BeginAlphaMask
            | DisplayCommand::EndAlphaMask => {
                return Err(RasterError::Validation(
                    "unexpected cross-tile or layer command inside tile batch".into(),
                ));
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_solid_rect_fast(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    color: LinearColor,
    clip: Option<Rect>,
    enc_lut: &[f32; SRGB_LUT_LEN],
    dec_lut: &[f32; SRGB_LUT_LEN],
    backend: SimdBackend,
) {
    if rect.is_empty() || color.a <= 0.0 {
        return;
    }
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
    let fb_w = framebuffer.width as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x0 = (effective.x0.ceil().max(0.0) as u32).clamp(x0, x1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x1 = (effective.x1.floor().max(0.0) as u32).clamp(inner_x0, x1);

    for y in y0..y1 {
        let oy = axis_coverage(effective.y0, effective.y1, exact_u32_to_f32(y) + 0.5);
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
                    blend_uniform_srgb_row(
                        &mut dst_row[lx..=lx],
                        premul.scaled_coverage(cov),
                        enc_lut,
                        dec_lut,
                        SimdBackend::Scalar,
                    );
                }
            }
            let lx0 = (inner_x0 - framebuffer.ox) as usize;
            let lx1 = (inner_x1 - framebuffer.ox) as usize;
            blend_uniform_srgb_row(&mut dst_row[lx0..lx1], premul, enc_lut, dec_lut, backend);
            for x in inner_x1..x1 {
                let cov = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    blend_uniform_srgb_row(
                        &mut dst_row[lx..=lx],
                        premul.scaled_coverage(cov),
                        enc_lut,
                        dec_lut,
                        SimdBackend::Scalar,
                    );
                }
            }
        } else {
            for x in x0..x1 {
                let ox = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                let cov = ox * oy;
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    blend_uniform_srgb_row(
                        &mut dst_row[lx..=lx],
                        premul.scaled_coverage(cov),
                        enc_lut,
                        dec_lut,
                        SimdBackend::Scalar,
                    );
                }
            }
        }
    }
}
