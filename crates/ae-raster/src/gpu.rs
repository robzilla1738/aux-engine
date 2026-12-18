//! Hybrid GPU rasterizer built on owned `ae-gpu` and `ae-shader`.
//!
//! Tier A batches axis-aligned rectangles into one instanced render draw. Tier B
//! builds sparse horizontal strip jobs, uploads flattened Bezier control geometry,
//! and analytically evaluates nonzero/even-odd coverage in a live GPU compute
//! shader. Command ordering is preserved by flushing batches at tier boundaries.
//!
//! Spec: Aux Engine SPEC §13 (Hybrid Tiered GPU Renderer, Tier A and Tier B).

use ae_gpu::{
    BackendKind, BufferBinding, BufferUsage, ComputeDispatch, Device, DrawCommand, Extent3d,
    GpuError, PixelFormat, PrimitiveTopology, RenderEntryPoints, RenderPassDesc, Texture,
    TextureUsage,
};

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor, PremulLinearColor, quantize_u8};
use crate::cpu::{REFERENCE_FLATTEN_TOLERANCE, REFERENCE_SAMPLES_PER_AXIS};
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment, Path};
use crate::scene::{DisplayCommand, DisplayScene, Image};

const TIER_A_WGSL: &str = r"
// sRGB electro-optical transfer (encode only). The hybrid framebuffer holds
// sRGB-encoded premultiplied values so fixed-function blending performs CSS
// sRGB compositing, exactly like the CPU reference rasterizer.
fn srgb_encode(c: f32) -> f32 {
    if (c <= 0.0031308) { return 12.92 * c; }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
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
    let sign = select(-1.0, 1.0, c >= 0.0);
    let a = abs(c);
    if (a <= 0.04045) { return c / 12.92; }
    return sign * pow((a + 0.055) / 1.055, 2.4);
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
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let x = input.position.x;
    let y = input.position.y;
    // CPU reference semantics first intersect the source rectangle and clip as
    // geometry, then evaluate the area coverage of that one intersection.
    // Multiplying independent rectangle coverages is not equivalent for
    // fractional edges: overlap lengths are subadditive in fractional parts.
    // The source rectangle was already snapped to the device pixel grid on the
    // host (Rect::pixel_snap), so only a fractional clip can leave the coverage
    // below one here.
    let effective_rect = vec4<f32>(
        max(input.rect.x, input.clip.x),
        max(input.rect.y, input.clip.y),
        min(input.rect.z, input.clip.z),
        min(input.rect.w, input.clip.w),
    );
    var coverage = rect_coverage_local(effective_rect, x, y);
    var color = input.color0;
    if (input.meta.x > 0.5) {
        color = gradient_color_local(
            input.gradient,
            input.color0,
            input.color1,
            x,
            y,
            input.meta.y,
            input.meta.z,
            input.meta.w,
        );
    }
    let alpha = color.w * coverage;
    let encoded = vec3<f32>(srgb_encode(color.x), srgb_encode(color.y), srgb_encode(color.z));
    return vec4<f32>(encoded * alpha, alpha);
}
";

const TIER_B_WGSL: &str = r"
// sRGB electro-optical transfer (encode only); see tier A.
fn srgb_encode(c: f32) -> f32 {
    if (c <= 0.0031308) { return 12.92 * c; }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}
@group(0) @binding(0) var<storage, read> params: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> edges: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> jobs: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> strip_edges: array<u32>;
@group(0) @binding(4) var<storage, read_write> framebuffer: array<vec4<f32>>;

fn inside_nonzero(x: f32, y: f32, first: u32, count: u32) -> bool {
    var winding = 0;
    for (var i = 0u; i < count; i = i + 1u) {
        let edge = edges[strip_edges[first + i]];
        let x0 = edge.x;
        let y0 = edge.y;
        let x1 = edge.z;
        let y1 = edge.w;
        let is_left = ((x1 - x0) * (y - y0)) - ((x - x0) * (y1 - y0));
        if (y0 <= y) {
            if (y1 > y && is_left > 0.0) {
                winding = winding + 1;
            }
        } else {
            if (y1 <= y && is_left < 0.0) {
                winding = winding - 1;
            }
        }
    }
    return winding != 0;
}

fn inside_even_odd(x: f32, y: f32, first: u32, count: u32) -> bool {
    var inside = false;
    for (var i = 0u; i < count; i = i + 1u) {
        let edge = edges[strip_edges[first + i]];
        let x0 = edge.x;
        let y0 = edge.y;
        let x1 = edge.z;
        let y1 = edge.w;
        if ((y0 <= y) != (y1 <= y)) {
            let x_intersection = x0 + (((y - y0) * (x1 - x0)) / (y1 - y0));
            if (x_intersection > x) {
                inside = !inside;
            }
        }
    }
    return inside;
}

fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    return clamp(min(edge1, hi) - max(edge0, lo), 0.0, 1.0);
}

fn sample_in_clip(clip: vec4<f32>, x: f32, y: f32) -> bool {
    return x >= clip.x && x < clip.z && y >= clip.y && y < clip.w;
}

fn source_over_premul(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    let inv_src_a = 1.0 - src.w;
    return vec4<f32>(
        src.x + (dst.x * inv_src_a),
        src.y + (dst.y * inv_src_a),
        src.z + (dst.z * inv_src_a),
        src.w + (dst.w * inv_src_a),
    );
}

@compute @workgroup_size(1, 1, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let job = jobs[gid.x];
    let width = u32(params[0].x);
    let tile_width = u32(params[0].z);
    let strip_height = u32(params[0].w);
    let samples = u32(params[1].x);
    let even_odd = params[1].y > 0.5;
    let path_color = params[2];
    let clip = params[3];
    let max_x = min(job.x + tile_width, width);
    let max_y = min(job.y + strip_height, u32(params[0].y));

    for (var py = job.y; py < max_y; py = py + 1u) {
        for (var px = job.x; px < max_x; px = px + 1u) {
            var covered = 0u;
            for (var sy = 0u; sy < samples; sy = sy + 1u) {
                let sample_y = f32(py) + ((f32(sy) + 0.5) / f32(samples));
                for (var sx = 0u; sx < samples; sx = sx + 1u) {
                    let sample_x = f32(px) + ((f32(sx) + 0.5) / f32(samples));
                    var hit = inside_nonzero(sample_x, sample_y, job.z, job.w);
                    if (even_odd) {
                        hit = inside_even_odd(sample_x, sample_y, job.z, job.w);
                    }
                    if (hit && sample_in_clip(clip, sample_x, sample_y)) {
                        covered = covered + 1u;
                    }
                }
            }
            let coverage = f32(covered) / f32(samples * samples);
            if (coverage > 0.0) {
                let index = (py * width) + px;
                let alpha = path_color.w * coverage;
                let encoded = vec3<f32>(
                    srgb_encode(path_color.x),
                    srgb_encode(path_color.y),
                    srgb_encode(path_color.z),
                );
                let src = vec4<f32>(
                    encoded.x * alpha,
                    encoded.y * alpha,
                    encoded.z * alpha,
                    alpha,
                );
                framebuffer[index] = source_over_premul(src, framebuffer[index]);
            }
        }
    }
}
";

/// Hybrid GPU rasterizer. Construction compiles both clean-room shaders on the
/// live backend driver; no system shader-compiler subprocess is used.
#[derive(Debug)]
pub struct HybridRasterizer {
    device: Device,
    quad_pipeline: ae_gpu::RenderPipeline,
    path_pipeline: ae_gpu::ComputePipeline,
}

impl HybridRasterizer {
    /// Creates the preferred live GPU backend and compiles both pipeline shaders.
    ///
    /// # Errors
    /// Returns GPU backend, shader, or pipeline errors. There is intentionally no
    /// silent CPU fallback in this constructor; use [`crate::CpuRasterizer`] when
    /// deterministic CPU execution is explicitly requested.
    pub fn new() -> Result<Self, RasterError> {
        let device = Device::new_preferred().map_err(RasterError::Gpu)?;
        Self::with_device(device)
    }

    /// Creates a hybrid rasterizer on an existing device.
    ///
    /// # Errors
    /// Returns shader compilation or pipeline creation errors.
    pub fn with_device(device: Device) -> Result<Self, RasterError> {
        let quad_library = device.compile_wgsl(TIER_A_WGSL).map_err(RasterError::Gpu)?;
        let quad_pipeline = device
            .create_render_pipeline(
                &quad_library,
                RenderEntryPoints {
                    vertex: "vs_main",
                    fragment: "fs_main",
                },
                PixelFormat::Rgba32Float,
            )
            .map_err(RasterError::Gpu)?;
        let path_library = device.compile_wgsl(TIER_B_WGSL).map_err(RasterError::Gpu)?;
        let path_pipeline = device
            .create_compute_pipeline(&path_library, "cs_main")
            .map_err(RasterError::Gpu)?;
        Ok(Self {
            device,
            quad_pipeline,
            path_pipeline,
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

    /// Rasterizes a scene through live GPU Tier A/Tier B pipelines.
    ///
    /// # Errors
    /// Returns validation, GPU allocation, command execution, or readback errors.
    pub fn rasterize(&self, scene: &DisplayScene) -> Result<Image, RasterError> {
        scene.validate()?;
        if self.device.backend() != BackendKind::Metal {
            return Err(RasterError::Gpu(GpuError::BackendUnavailable(
                "hybrid raster execution is currently hardware-verified only on Metal; Vulkan execution is implemented behind Linux cfgs but untested",
            )));
        }
        let usage = TextureUsage::RENDER_TARGET
            .union(TextureUsage::COPY_SRC)
            .union(TextureUsage::COPY_DST);
        let mut target = self
            .device
            .create_texture(
                Extent3d::new(scene.width, scene.height, 1),
                PixelFormat::Rgba32Float,
                usage,
            )
            .map_err(RasterError::Gpu)?;

        // Initialize once up front so path-only scenes never read undefined texture
        // memory and path/rect interleaving always composites over the background.
        write_background_to_texture(&self.device, &mut target, scene)?;
        let mut batch = Vec::new();
        for command in &scene.commands {
            match command {
                DisplayCommand::SolidRect { rect, color, clip } => {
                    if let Some(clip) = effective_clip(*clip, scene)
                        && rect.intersection(clip).is_some()
                    {
                        batch.push(QuadInstanceData::solid(*rect, *color, clip));
                    }
                }
                DisplayCommand::LinearGradientRect {
                    rect,
                    gradient,
                    clip,
                } => {
                    gradient.validate()?;
                    if let Some(clip) = effective_clip(*clip, scene)
                        && rect.intersection(clip).is_some()
                    {
                        batch.push(QuadInstanceData::gradient(*rect, *gradient, clip));
                    }
                }
                DisplayCommand::FillPath {
                    path,
                    fill_rule,
                    color,
                    clip,
                } => {
                    if effective_clip(*clip, scene).is_some() {
                        self.flush_tier_a(scene, &mut target, &mut batch)?;
                        self.execute_tier_b(scene, &mut target, path, *fill_rule, *color, *clip)?;
                    }
                }
                DisplayCommand::GlyphRun { .. } => {
                    // Glyph masks are produced and composited by the CPU Tier A
                    // atlas. Uploading them as GPU textures is a separate pipeline
                    // that this tier does not have; a silent CPU fallback inside a
                    // GPU scene would break the exact CPU/GPU equivalence contract.
                    return Err(RasterError::Unsupported(
                        "glyph runs rasterize through the CPU Tier A glyph atlas; the hybrid GPU path has no glyph mask pipeline yet"
                            .into(),
                    ));
                }
                DisplayCommand::Image { .. } | DisplayCommand::RepeatedImage { .. } => {
                    // Textured quads are a Tier A instanced batch that does not
                    // exist yet; the CPU reference rasterizer owns image blits.
                    return Err(RasterError::Unsupported(
                        "image blits rasterize on the CPU reference path; the hybrid GPU path has no texture pipeline yet".into(),
                    ));
                }
                DisplayCommand::BeginLayer
                | DisplayCommand::EndLayer { .. }
                | DisplayCommand::BeginClipLayer
                | DisplayCommand::EndClipLayer { .. }
                | DisplayCommand::BeginAlphaMask
                | DisplayCommand::EndAlphaMask
                | DisplayCommand::BackdropFilter { .. }
                | DisplayCommand::FillGradient { .. } => {
                    return Err(RasterError::Unsupported(
                        "opacity, clip, backdrop, and multi-stop gradient layers rasterize on the CPU reference path".into(),
                    ));
                }
            }
        }
        self.flush_tier_a(scene, &mut target, &mut batch)?;

        let premul_bytes = self
            .device
            .read_texture(&target)
            .map_err(RasterError::Gpu)?;
        let rgba = premul_srgb_to_rgba8(&premul_bytes)?;
        Image::new(scene.width, scene.height, rgba)
    }

    fn flush_tier_a(
        &self,
        scene: &DisplayScene,
        target: &mut Texture,
        batch: &mut Vec<QuadInstanceData>,
    ) -> Result<(), RasterError> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut instance_bytes = Vec::with_capacity(batch.len().saturating_mul(96));
        for instance in batch.iter() {
            instance.encode_into(&mut instance_bytes);
        }
        let instance_buffer = self
            .device
            .create_buffer_with_data(
                &instance_bytes,
                BufferUsage::STORAGE_READ.union(BufferUsage::VERTEX),
            )
            .map_err(RasterError::Gpu)?;
        let viewport = [
            exact_u32_to_f32(scene.width),
            exact_u32_to_f32(scene.height),
            0.0,
            0.0,
        ];
        let mut viewport_bytes = Vec::with_capacity(16);
        for value in viewport {
            push_f32(&mut viewport_bytes, value);
        }
        let viewport_buffer = self
            .device
            .create_buffer_with_data(&viewport_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let instance_count = u32::try_from(batch.len()).map_err(|_| {
            RasterError::Validation("too many quad instances for one GPU draw".into())
        })?;
        let bindings = [
            BufferBinding {
                buffer: &instance_buffer,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &viewport_buffer,
                offset: 0,
                index: 1,
            },
        ];
        self.device
            .execute_render_pass(RenderPassDesc {
                pipeline: &self.quad_pipeline,
                target,
                clear_color: None,
                vertex_buffers: &bindings,
                draw: DrawCommand {
                    topology: PrimitiveTopology::TriangleList,
                    first_vertex: 0,
                    vertex_count: 6,
                    instance_count,
                },
            })
            .map_err(RasterError::Gpu)?;
        batch.clear();
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn execute_tier_b(
        &self,
        scene: &DisplayScene,
        target: &mut Texture,
        path: &Path,
        fill_rule: FillRule,
        color: LinearColor,
        clip: Option<Rect>,
    ) -> Result<(), RasterError> {
        let Some(clip) = effective_clip(clip, scene) else {
            return Ok(());
        };
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
        if segments.is_empty() {
            return Ok(());
        }
        if self.device.backend() != BackendKind::Metal {
            return Err(RasterError::Gpu(GpuError::BackendUnavailable(
                "Tier B sparse-strip compute execution requires a tested Metal backend in this milestone",
            )));
        }
        let mut linear = self.device.read_texture(target).map_err(RasterError::Gpu)?;
        let prepared = prepare_strip_jobs(scene.width, scene.height, &segments)?;
        if prepared.job_count == 0 {
            return Ok(());
        }

        let mut params = Vec::with_capacity(64);
        for value in [
            exact_u32_to_f32(scene.width),
            exact_u32_to_f32(scene.height),
            exact_u32_to_f32(prepared.tile_width),
            exact_u32_to_f32(prepared.strip_height),
        ] {
            push_f32(&mut params, value);
        }
        for value in [
            exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS),
            if fill_rule == FillRule::EvenOdd {
                1.0
            } else {
                0.0
            },
            0.0,
            0.0,
        ] {
            push_f32(&mut params, value);
        }
        for value in [color.r, color.g, color.b, color.a] {
            push_f32(&mut params, value);
        }
        for value in [clip.x0, clip.y0, clip.x1, clip.y1] {
            push_f32(&mut params, value);
        }

        let params_buffer = self
            .device
            .create_buffer_with_data(&params, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let edges_buffer = self
            .device
            .create_buffer_with_data(&prepared.edge_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let jobs_buffer = self
            .device
            .create_buffer_with_data(&prepared.job_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let strip_buffer = self
            .device
            .create_buffer_with_data(&prepared.strip_edge_bytes, BufferUsage::STORAGE_READ)
            .map_err(RasterError::Gpu)?;
        let framebuffer_buffer = self
            .device
            .create_buffer_with_data(
                &linear,
                BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC),
            )
            .map_err(RasterError::Gpu)?;

        let bindings = [
            BufferBinding {
                buffer: &params_buffer,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &edges_buffer,
                offset: 0,
                index: 1,
            },
            BufferBinding {
                buffer: &jobs_buffer,
                offset: 0,
                index: 2,
            },
            BufferBinding {
                buffer: &strip_buffer,
                offset: 0,
                index: 3,
            },
            BufferBinding {
                buffer: &framebuffer_buffer,
                offset: 0,
                index: 4,
            },
        ];
        let job_count = u32::try_from(prepared.job_count)
            .map_err(|_| RasterError::Validation("too many sparse-strip GPU jobs".into()))?;
        self.device
            .execute_compute(ComputeDispatch {
                pipeline: &self.path_pipeline,
                bindings: &bindings,
                threads: Extent3d::new(job_count, 1, 1),
                threads_per_workgroup: Extent3d::new(1, 1, 1),
            })
            .map_err(RasterError::Gpu)?;

        let readback = self
            .device
            .read_buffer(&framebuffer_buffer, 0, linear.len())
            .map_err(RasterError::Gpu)?;
        linear.copy_from_slice(&readback);
        self.device
            .write_texture(target, &linear)
            .map_err(RasterError::Gpu)?;
        Ok(())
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
        values[20] = 0.0;
        Self { values }
    }

    fn gradient(rect: Rect, gradient: crate::scene::LinearGradient, clip: Rect) -> Self {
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

#[derive(Debug)]
struct PreparedStripJobs {
    edge_bytes: Vec<u8>,
    job_bytes: Vec<u8>,
    strip_edge_bytes: Vec<u8>,
    job_count: usize,
    tile_width: u32,
    strip_height: u32,
}

fn prepare_strip_jobs(
    width: u32,
    height: u32,
    segments: &[LineSegment],
) -> Result<PreparedStripJobs, RasterError> {
    let tile_width = 16_u32;
    let strip_height = 4_u32;
    let mut edge_bytes = Vec::with_capacity(segments.len().saturating_mul(16));
    for segment in segments {
        for value in [segment.from.x, segment.from.y, segment.to.x, segment.to.y] {
            push_f32(&mut edge_bytes, value);
        }
    }

    let strip_count = height.saturating_add(strip_height - 1) / strip_height;
    let tile_count = width.saturating_add(tile_width - 1) / tile_width;
    let mut job_bytes = Vec::new();
    let mut strip_edge_bytes = Vec::new();
    let mut job_count = 0_usize;
    for strip in 0..strip_count {
        let strip_y0 = exact_u32_to_f32(strip) * exact_u32_to_f32(strip_height);
        let strip_y1 = (strip_y0 + exact_u32_to_f32(strip_height)).min(exact_u32_to_f32(height));
        let first_index = strip_edge_bytes.len() / 4;
        let mut count = 0_u32;
        for (edge_index, segment) in segments.iter().enumerate() {
            let edge_y0 = segment.from.y.min(segment.to.y);
            let edge_y1 = segment.from.y.max(segment.to.y);
            if edge_y1 >= strip_y0 && edge_y0 <= strip_y1 {
                push_u32(
                    &mut strip_edge_bytes,
                    u32::try_from(edge_index).map_err(|_| {
                        RasterError::Validation("sparse-strip edge index exceeds u32".into())
                    })?,
                );
                count += 1;
            }
        }
        if count == 0 {
            continue;
        }
        for tile in 0..tile_count {
            for value in [
                tile * tile_width,
                strip * strip_height,
                u32::try_from(first_index).map_err(|_| {
                    RasterError::Validation("sparse-strip edge-reference index exceeds u32".into())
                })?,
                count,
            ] {
                push_u32(&mut job_bytes, value);
            }
            job_count += 1;
        }
    }
    Ok(PreparedStripJobs {
        edge_bytes,
        job_bytes,
        strip_edge_bytes,
        job_count,
        tile_width,
        strip_height,
    })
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

fn write_background_to_texture(
    device: &Device,
    target: &mut Texture,
    scene: &DisplayScene,
) -> Result<(), RasterError> {
    let background = PremulLinearColor::from_straight(scene.background);
    let pixel_count = usize::try_from(scene.width)
        .ok()
        .and_then(|w| {
            usize::try_from(scene.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .ok_or_else(|| RasterError::Validation("scene pixel count overflows usize".into()))?;
    let mut bytes = Vec::with_capacity(pixel_count.saturating_mul(16));
    for _ in 0..pixel_count {
        for value in [background.r, background.g, background.b, background.a] {
            push_f32(&mut bytes, value);
        }
    }
    device
        .write_texture(target, &bytes)
        .map_err(RasterError::Gpu)
}

fn premul_srgb_to_rgba8(encoded: &[u8]) -> Result<Vec<u8>, RasterError> {
    // The hybrid framebuffer holds sRGB-encoded premultiplied values, so
    // readback only un-premultiplies and quantizes; no transfer applies.
    if !encoded.len().is_multiple_of(16) {
        return Err(RasterError::Validation(
            "premultiplied sRGB framebuffer byte length is not vec4-aligned".into(),
        ));
    }
    let mut out = Vec::with_capacity((encoded.len() / 16).saturating_mul(4));
    for texel in encoded.as_chunks::<16>().0 {
        let mut values = [0.0_f32; 4];
        for (channel_index, value) in values.iter_mut().enumerate() {
            let start = channel_index * 4;
            *value = f32::from_le_bytes([
                texel[start],
                texel[start + 1],
                texel[start + 2],
                texel[start + 3],
            ]);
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

fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    use crate::cpu::CpuRasterizer;

    #[test]
    fn tier_a_and_tier_b_wgsl_compile_cleanly() -> Result<(), RasterError> {
        ae_shader::parse_wgsl(TIER_A_WGSL)
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        ae_shader::parse_wgsl(TIER_B_WGSL)
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        ae_shader::compile_wgsl_to_msl(TIER_A_WGSL)
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        ae_shader::compile_wgsl_to_msl(TIER_B_WGSL)
            .map_err(|err| RasterError::Validation(err.to_string()))?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_hybrid_matches_cpu_within_one_lsb() -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let green = LinearColor::new(0.0, 0.5, 0.0, 1.0)?;
        let mut builder = crate::path::Path::builder();
        builder.move_to(34.0, 8.0)?;
        builder.line_to(58.0, 32.0)?;
        builder.line_to(34.0, 56.0)?;
        builder.close();
        let scene = DisplayScene::new(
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
                    gradient: crate::scene::LinearGradient {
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
                    path: builder.finish(),
                    fill_rule: FillRule::NonZero,
                    color: red,
                    clip: None,
                },
            ],
        )?;
        let cpu = CpuRasterizer::new().rasterize(&scene)?;
        let hybrid = HybridRasterizer::new()?;
        let gpu = hybrid.rasterize(&scene)?;
        assert_eq!(cpu.width, gpu.width);
        assert_eq!(cpu.height, gpu.height);
        let mut max_delta = 0_u8;
        let mut diff_pixels = 0_usize;
        let mut samples = Vec::new();
        for pixel_index in 0..(64_usize * 64_usize) {
            let mut pixel_delta = 0_u8;
            for channel in 0..4_usize {
                let index = pixel_index * 4 + channel;
                let delta = cpu.pixels[index].abs_diff(gpu.pixels[index]);
                pixel_delta = pixel_delta.max(delta);
                max_delta = max_delta.max(delta);
            }
            if pixel_delta > 1 {
                diff_pixels += 1;
                if samples.len() < 20 {
                    let x = pixel_index % 64;
                    let y = pixel_index / 64;
                    samples.push(format!(
                        "({x},{y}) cpu={:?} gpu={:?}",
                        &cpu.pixels[pixel_index * 4..pixel_index * 4 + 4],
                        &gpu.pixels[pixel_index * 4..pixel_index * 4 + 4]
                    ));
                }
            }
        }
        assert!(
            max_delta <= 1,
            "live Metal output differs from CPU golden by {max_delta} LSB in {diff_pixels} pixels: {}",
            samples.join("; ")
        );
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_path_only_scene_has_background_and_matches_cpu() -> Result<(), RasterError> {
        let mut builder = crate::path::Path::builder();
        builder.move_to(2.0, 2.0)?;
        builder.line_to(14.0, 2.0)?;
        builder.line_to(8.0, 14.0)?;
        builder.close();
        let scene = DisplayScene::new(
            16,
            16,
            LinearColor::WHITE,
            vec![DisplayCommand::FillPath {
                path: builder.finish(),
                fill_rule: FillRule::NonZero,
                color: LinearColor::BLACK,
                clip: None,
            }],
        )?;
        let cpu = CpuRasterizer::new().rasterize(&scene)?;
        let gpu = HybridRasterizer::new()?.rasterize(&scene)?;
        assert_eq!(cpu.pixel(0, 0), Some([255, 255, 255, 255]));
        assert_eq!(gpu.pixel(0, 0), Some([255, 255, 255, 255]));
        let max_delta = cpu
            .pixels
            .iter()
            .zip(&gpu.pixels)
            .fold(0_u8, |max, (a, b)| max.max(a.abs_diff(*b)));
        assert!(max_delta <= 1, "path-only max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn assert_cpu_gpu_within_one_lsb(scene: &DisplayScene) -> Result<u8, RasterError> {
        let cpu = CpuRasterizer::new().rasterize(scene)?;
        let gpu = HybridRasterizer::new()?.rasterize(scene)?;
        let mut max_delta = 0_u8;
        for (index, (cpu_px, gpu_px)) in cpu.pixels.iter().zip(&gpu.pixels).enumerate() {
            let delta = cpu_px.abs_diff(*gpu_px);
            if delta > max_delta {
                max_delta = delta;
            }
            assert!(
                delta <= 1,
                "byte {index} cpu={cpu_px} gpu={gpu_px} delta={delta}"
            );
        }
        Ok(max_delta)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_fractional_rect_clip_intersection_matches_cpu() -> Result<(), RasterError> {
        let color = LinearColor::new(0.8, 0.2, 0.1, 0.75)?;
        let scene = DisplayScene::new(
            12,
            9,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(1.31, 0.74, 10.87, 8.19)?,
                color,
                clip: Some(Rect::new(2.62, 1.43, 8.71, 7.66)?),
            }],
        )?;
        let max_delta = assert_cpu_gpu_within_one_lsb(&scene)?;
        assert!(max_delta <= 1, "fractional clip max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_interleaved_fractional_clip_alpha_matches_cpu() -> Result<(), RasterError> {
        let mut builder = crate::path::Path::builder();
        builder.move_to(1.2, 2.3)?;
        builder.line_to(14.8, 1.4)?;
        builder.line_to(11.6, 13.9)?;
        builder.close();
        let scene = DisplayScene::new(
            17,
            15,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::FillPath {
                    path: builder.finish(),
                    fill_rule: FillRule::NonZero,
                    color: LinearColor::new(0.9, 0.1, 0.0, 0.4)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(2.27, 3.41, 15.83, 13.78)?,
                    color: LinearColor::new(0.0, 0.25, 0.9, 0.55)?,
                    clip: Some(Rect::new(4.13, 2.66, 12.47, 11.29)?),
                },
            ],
        )?;
        let max_delta = assert_cpu_gpu_within_one_lsb(&scene)?;
        assert!(
            max_delta <= 1,
            "interleaved fractional clip max delta {max_delta}"
        );
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_transparent_overlapping_alpha_matches_cpu() -> Result<(), RasterError> {
        let red_half = LinearColor::new(1.0, 0.0, 0.0, 0.5)?;
        let blue_half = LinearColor::new(0.0, 0.0, 1.0, 0.5)?;
        let scene = DisplayScene::new(
            24,
            24,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::SolidRect {
                    rect: Rect::new(2.25, 2.25, 17.75, 17.75)?,
                    color: red_half,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(8.25, 6.25, 21.75, 20.75)?,
                    color: blue_half,
                    clip: None,
                },
            ],
        )?;
        let max_delta = assert_cpu_gpu_within_one_lsb(&scene)?;
        assert!(max_delta <= 1, "transparent alpha max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_interleaved_alpha_path_rect_path_matches_cpu() -> Result<(), RasterError> {
        let mut first = crate::path::Path::builder();
        first.move_to(2.2, 2.4)?;
        first.line_to(21.8, 4.1)?;
        first.line_to(9.0, 19.8)?;
        // Deliberately not closed: filling must implicitly close this subpath.
        let mut second = crate::path::Path::builder();
        second.move_to(14.0, 3.0)?;
        second.line_to(23.0, 13.5)?;
        second.line_to(12.5, 22.0)?;
        second.line_to(8.5, 11.0)?;
        second.close();
        let scene = DisplayScene::new(
            26,
            26,
            LinearColor::TRANSPARENT,
            vec![
                DisplayCommand::FillPath {
                    path: first.finish(),
                    fill_rule: FillRule::NonZero,
                    color: LinearColor::new(1.0, 0.15, 0.0, 0.45)?,
                    clip: None,
                },
                DisplayCommand::SolidRect {
                    rect: Rect::new(5.5, 5.5, 19.5, 18.5)?,
                    color: LinearColor::new(0.0, 0.2, 1.0, 0.5)?,
                    clip: None,
                },
                DisplayCommand::FillPath {
                    path: second.finish(),
                    fill_rule: FillRule::NonZero,
                    color: LinearColor::new(0.0, 0.8, 0.2, 0.35)?,
                    clip: None,
                },
            ],
        )?;
        let max_delta = assert_cpu_gpu_within_one_lsb(&scene)?;
        assert!(max_delta <= 1, "interleaved alpha max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_clipped_even_odd_self_intersecting_path_matches_cpu() -> Result<(), RasterError> {
        let mut star = crate::path::Path::builder();
        star.move_to(4.0, 13.0)?;
        star.line_to(24.0, 13.0)?;
        star.line_to(8.0, 24.0)?;
        star.line_to(14.0, 3.0)?;
        star.line_to(20.0, 24.0)?;
        // Open self-intersecting contour is implicitly closed for filling.
        let scene = DisplayScene::new(
            28,
            28,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::FillPath {
                path: star.finish(),
                fill_rule: FillRule::EvenOdd,
                color: LinearColor::new(0.9, 0.3, 0.1, 0.7)?,
                clip: Some(Rect::new(6.25, 5.5, 22.75, 21.25)?),
            }],
        )?;
        let max_delta = assert_cpu_gpu_within_one_lsb(&scene)?;
        assert!(max_delta <= 1, "clipped even-odd max delta {max_delta}");
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_missing_and_extra_geometry_are_observably_compared() -> Result<(), RasterError> {
        let base = DisplayScene::new(
            20,
            20,
            LinearColor::TRANSPARENT,
            vec![DisplayCommand::SolidRect {
                rect: Rect::new(2.0, 2.0, 18.0, 18.0)?,
                color: LinearColor::new(0.2, 0.4, 1.0, 0.4)?,
                clip: None,
            }],
        )?;
        let mut triangle = crate::path::Path::builder();
        triangle.move_to(8.0, 5.0)?;
        triangle.line_to(17.0, 15.0)?;
        triangle.line_to(4.0, 15.0)?;
        triangle.close();
        let mut commands = base.commands.clone();
        commands.push(DisplayCommand::FillPath {
            path: triangle.finish(),
            fill_rule: FillRule::NonZero,
            color: LinearColor::new(1.0, 0.0, 0.0, 0.6)?,
            clip: None,
        });
        let with_extra = DisplayScene::new(20, 20, LinearColor::TRANSPARENT, commands)?;
        let base_cpu = CpuRasterizer::new().rasterize(&base)?;
        let extra_cpu = CpuRasterizer::new().rasterize(&with_extra)?;
        assert_ne!(
            base_cpu.pixel(12, 12),
            extra_cpu.pixel(12, 12),
            "CPU oracle must observe the additional triangle"
        );
        assert_eq!(
            base_cpu.pixel(1, 1),
            extra_cpu.pixel(1, 1),
            "pixels outside the additional geometry must remain unchanged"
        );
        assert_cpu_gpu_within_one_lsb(&base)?;
        assert_cpu_gpu_within_one_lsb(&with_extra)?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_empty_offscreen_and_disjoint_clips_render_zero_pixels_matching_cpu()
    -> Result<(), RasterError> {
        let red = LinearColor::new(1.0, 0.0, 0.0, 1.0)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)?;
        let empty_clip = Some(Rect::new(0.0, 0.0, 0.0, 0.0)?);
        let offscreen_clip = Some(Rect::new(100.0, 100.0, 120.0, 120.0)?);
        let disjoint_clip = Some(Rect::new(10.0, 10.0, 14.0, 14.0)?);

        let mut tri = crate::path::Path::builder();
        tri.move_to(2.0, 2.0)?;
        tri.line_to(14.0, 2.0)?;
        tri.line_to(8.0, 14.0)?;
        tri.close();
        let tri_path = tri.finish();

        let scenes = [
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::SolidRect {
                    rect: Rect::new(2.0, 2.0, 14.0, 14.0)?,
                    color: red,
                    clip: empty_clip,
                }],
            )?,
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::SolidRect {
                    rect: Rect::new(2.0, 2.0, 14.0, 14.0)?,
                    color: red,
                    clip: offscreen_clip,
                }],
            )?,
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::SolidRect {
                    rect: Rect::new(2.0, 2.0, 6.0, 6.0)?,
                    color: red,
                    clip: disjoint_clip,
                }],
            )?,
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::LinearGradientRect {
                    rect: Rect::new(2.0, 2.0, 14.0, 14.0)?,
                    gradient: crate::scene::LinearGradient {
                        x0: 2.0,
                        y0: 2.0,
                        x1: 14.0,
                        y1: 14.0,
                        start_color: red,
                        end_color: blue,
                        start_pos: 0.0,
                        end_pos: 1.0,
                        interpolation: ColorSpace::LinearSrgb,
                    },
                    clip: empty_clip,
                }],
            )?,
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::FillPath {
                    path: tri_path.clone(),
                    fill_rule: FillRule::NonZero,
                    color: red,
                    clip: empty_clip,
                }],
            )?,
            DisplayScene::new(
                16,
                16,
                LinearColor::TRANSPARENT,
                vec![DisplayCommand::FillPath {
                    path: tri_path,
                    fill_rule: FillRule::NonZero,
                    color: red,
                    clip: offscreen_clip,
                }],
            )?,
        ];

        let cpu = CpuRasterizer::new();
        let gpu = HybridRasterizer::new()?;
        for scene in &scenes {
            let cpu_img = cpu.rasterize(scene)?;
            let gpu_img = gpu.rasterize(scene)?;
            assert_eq!(cpu_img.pixels, gpu_img.pixels);
            assert!(
                gpu_img.pixels.iter().all(|&b| b == 0),
                "empty/offscreen/disjoint clip must render zero pixels on GPU"
            );
        }
        Ok(())
    }
}
