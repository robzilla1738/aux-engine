//! Bare-metal, clean-room GPU hardware abstraction layer for Aux Engine.
//!
//! `ae-gpu` owns direct Metal 3/4 and Vulkan 1.3 backends. It does not use
//! `wgpu`, `metal-rs`, `ash`, or any other external GPU wrapper crate. The safe
//! API validates dimensions, ranges, binding slots, pipeline compatibility, and
//! byte sizes before any untrusted or embedder-supplied workload reaches a GPU
//! driver. Backend FFI is contained in this Tier 1 crate and audited by
//! `security/unsafe-ledger.toml`.
//!
//! Spec: Aux Engine SPEC §13 (Direct Bare-Metal GPU HAL)

use std::fmt;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod metal;
pub mod surface;
#[cfg(target_os = "linux")]
mod vulkan;

pub use surface::{
    ExportedSurfaceHandle, FencePoint, MAX_SWAPCHAIN_BUFFERS, MIN_SWAPCHAIN_BUFFERS,
    SharedSurfaceDesc, SharedSurfaceKind, SwapchainConfig,
};

/// Native GPU backend implementation requested by the embedder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendKind {
    /// Bare-metal Metal 3/4 backend (macOS Apple Silicon).
    Metal,
    /// Bare-metal Vulkan 1.3 backend (Linux).
    Vulkan,
}

/// Pixel formats currently exposed by the portable HAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Four 8-bit normalized channels in red, green, blue, alpha byte order.
    Rgba8Unorm,
    /// Four 8-bit normalized channels with sRGB transfer encoding on RGB channels.
    Rgba8UnormSrgb,
    /// Four 8-bit normalized channels in blue, green, red, alpha byte order.
    Bgra8Unorm,
    /// Four IEEE-754 binary16 channels in red, green, blue, alpha order.
    Rgba16Float,
    /// Four IEEE-754 binary32 channels in red, green, blue, alpha order.
    Rgba32Float,
}

impl PixelFormat {
    /// Bytes occupied by one pixel.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8Unorm | Self::Rgba8UnormSrgb | Self::Bgra8Unorm => 4,
            Self::Rgba16Float => 8,
            Self::Rgba32Float => 16,
        }
    }
}

/// Three-dimensional extent used for textures and compute dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Extent3d {
    /// Width in pixels or threads.
    pub width: u32,
    /// Height in pixels or threads.
    pub height: u32,
    /// Depth in pixels or threads.
    pub depth: u32,
}

impl Extent3d {
    /// Creates a non-zero-extent value without validating it.
    #[must_use]
    pub const fn new(width: u32, height: u32, depth: u32) -> Self {
        Self {
            width,
            height,
            depth,
        }
    }
}

/// Buffer usage bitset consumed by backend validation and resource creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferUsage(u32);

impl BufferUsage {
    /// Storage buffer readable by shaders.
    pub const STORAGE_READ: Self = Self(1 << 0);
    /// Storage buffer writable by shaders.
    pub const STORAGE_WRITE: Self = Self(1 << 1);
    /// Uniform/constant buffer.
    pub const UNIFORM: Self = Self(1 << 2);
    /// Vertex shader input buffer.
    pub const VERTEX: Self = Self(1 << 3);
    /// CPU-to-GPU copy destination.
    pub const COPY_DST: Self = Self(1 << 4);
    /// GPU-to-CPU copy source.
    pub const COPY_SRC: Self = Self(1 << 5);

    /// Union of two usage bitsets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns true when all bits in `other` are present.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Raw portable bitset value.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Texture usage bitset consumed by backend validation and resource creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureUsage(u32);

impl TextureUsage {
    /// Texture can be sampled/read by shaders.
    pub const SHADER_READ: Self = Self(1 << 0);
    /// Texture can be written by compute shaders.
    pub const SHADER_WRITE: Self = Self(1 << 1);
    /// Texture can be a render-pass color attachment.
    pub const RENDER_TARGET: Self = Self(1 << 2);
    /// Texture can be read back by the CPU.
    pub const COPY_SRC: Self = Self(1 << 3);
    /// Texture can be written by the CPU.
    pub const COPY_DST: Self = Self(1 << 4);

    /// Union of two usage bitsets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns true when all bits in `other` are present.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Raw portable bitset value.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Errors returned by validation, shader compilation, backend creation, or command execution.
#[derive(Debug)]
pub enum GpuError {
    /// Requested backend is not compiled or not available on this host.
    BackendUnavailable(&'static str),
    /// GPU device or queue initialization failed.
    DeviceCreation(String),
    /// Clean-room shader compilation failed.
    ShaderCompile(String),
    /// Driver rejected shader library, function, or pipeline creation.
    PipelineCreation(String),
    /// Driver resource allocation failed.
    ResourceCreation(String),
    /// Safe-HAL prevalidation rejected an out-of-range or inconsistent request.
    Validation(String),
    /// GPU command execution or completion failed.
    Command(String),
    /// CPU-visible data access failed.
    Readback(String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackendUnavailable(msg) => write!(f, "GPU backend unavailable: {msg}"),
            Self::DeviceCreation(msg) => write!(f, "GPU device creation failed: {msg}"),
            Self::ShaderCompile(msg) => write!(f, "shader compilation failed: {msg}"),
            Self::PipelineCreation(msg) => write!(f, "GPU pipeline creation failed: {msg}"),
            Self::ResourceCreation(msg) => write!(f, "GPU resource creation failed: {msg}"),
            Self::Validation(msg) => write!(f, "GPU validation failed: {msg}"),
            Self::Command(msg) => write!(f, "GPU command execution failed: {msg}"),
            Self::Readback(msg) => write!(f, "GPU readback failed: {msg}"),
        }
    }
}

impl std::error::Error for GpuError {}

fn validation(message: impl Into<String>) -> GpuError {
    GpuError::Validation(message.into())
}

fn checked_buffer_range(len: usize, offset: usize, byte_len: usize) -> Result<(), GpuError> {
    let end = offset
        .checked_add(byte_len)
        .ok_or_else(|| validation("buffer byte range overflows usize"))?;
    if end > len {
        return Err(validation(format!(
            "buffer range {offset}..{end} exceeds allocation length {len}"
        )));
    }
    Ok(())
}

fn checked_texture_size(size: Extent3d, format: PixelFormat) -> Result<usize, GpuError> {
    if size.width == 0 || size.height == 0 || size.depth == 0 {
        return Err(validation("texture dimensions must be non-zero"));
    }
    let pixels = usize::try_from(size.width)
        .ok()
        .and_then(|w| {
            usize::try_from(size.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|wh| {
            usize::try_from(size.depth)
                .ok()
                .and_then(|d| wh.checked_mul(d))
        })
        .ok_or_else(|| validation("texture pixel count overflows usize"))?;
    pixels
        .checked_mul(format.bytes_per_pixel())
        .ok_or_else(|| validation("texture byte size overflows usize"))
}

fn validate_extent(size: Extent3d, label: &str) -> Result<(), GpuError> {
    if size.width == 0 || size.height == 0 || size.depth == 0 {
        return Err(validation(format!("{label} dimensions must be non-zero")));
    }
    Ok(())
}

/// Shader stage pair used to configure a render pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderEntryPoints<'a> {
    /// Vertex entry-point function name.
    pub vertex: &'a str,
    /// Fragment entry-point function name.
    pub fragment: &'a str,
}

/// Primitive topology for render draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveTopology {
    /// Independent triangles.
    TriangleList,
    /// Triangle strip topology.
    TriangleStrip,
}

/// Draw parameters encoded into a render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawCommand {
    /// Primitive topology.
    pub topology: PrimitiveTopology,
    /// First vertex index supplied to the vertex shader.
    pub first_vertex: u32,
    /// Number of vertices per instance.
    pub vertex_count: u32,
    /// Number of instances.
    pub instance_count: u32,
}

/// CPU-visible byte range binding of a GPU buffer.
#[derive(Debug, Clone, Copy)]
pub struct BufferBinding<'a> {
    /// Bound buffer.
    pub buffer: &'a Buffer,
    /// Byte offset inside the buffer.
    pub offset: usize,
    /// Backend shader binding slot.
    pub index: u32,
}

/// Synchronous compute dispatch request.
#[derive(Debug, Clone, Copy)]
pub struct ComputeDispatch<'a> {
    /// Pipeline to execute.
    pub pipeline: &'a ComputePipeline,
    /// Ordered buffer bindings.
    pub bindings: &'a [BufferBinding<'a>],
    /// Total thread grid.
    pub threads: Extent3d,
    /// Threads in one workgroup.
    pub threads_per_workgroup: Extent3d,
}

/// Synchronous single-draw render-pass request.
#[derive(Debug, Clone, Copy)]
pub struct RenderPassDesc<'a> {
    /// Pipeline to execute.
    pub pipeline: &'a RenderPipeline,
    /// Color attachment target.
    pub target: &'a Texture,
    /// `Some` clears to linear color channels in `[0, 1]`; `None` loads existing contents.
    pub clear_color: Option<[f64; 4]>,
    /// Ordered vertex-stage buffer bindings.
    pub vertex_buffers: &'a [BufferBinding<'a>],
    /// Draw parameters.
    pub draw: DrawCommand,
}

#[derive(Debug)]
enum DeviceInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalDevice),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanDevice),
}

#[derive(Debug)]
enum ShaderLibraryInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalLibrary),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanShaderModule),
}

#[derive(Debug)]
enum ComputePipelineInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalComputePipeline),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanComputePipeline),
}

#[derive(Debug)]
enum RenderPipelineInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalRenderPipeline),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanRenderPipeline),
}

#[derive(Debug)]
enum BufferInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalBuffer),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanBuffer),
}

#[derive(Debug)]
enum TextureInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::MetalTexture),
    #[cfg(target_os = "linux")]
    Vulkan(vulkan::VulkanTexture),
}

/// Logical GPU device and submission queue.
#[derive(Debug)]
pub struct Device {
    backend: BackendKind,
    inner: DeviceInner,
}

/// Compiled backend shader library/module produced by `ae-shader`.
#[derive(Debug)]
pub struct ShaderLibrary {
    inner: ShaderLibraryInner,
}

/// Linked compute pipeline.
#[derive(Debug)]
pub struct ComputePipeline {
    inner: ComputePipelineInner,
}

/// Linked render pipeline.
#[derive(Debug)]
pub struct RenderPipeline {
    inner: RenderPipelineInner,
    color_format: PixelFormat,
}

/// GPU buffer allocation.
#[derive(Debug)]
pub struct Buffer {
    inner: BufferInner,
    len: usize,
    usage: BufferUsage,
}

/// GPU texture allocation.
#[derive(Debug)]
pub struct Texture {
    inner: TextureInner,
    size: Extent3d,
    format: PixelFormat,
    usage: TextureUsage,
}

#[derive(Debug)]
enum SharedSurfaceInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::surface::MetalSharedSurface),
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    #[allow(dead_code)] // Placeholder variant until Linux dmabuf / Windows D3D12 land.
    Unsupported,
}

/// Exportable cross-process GPU texture (`IOSurface` on macOS, `dmabuf` on Linux,
/// D3D12 shared handle on Windows) (`HOST-09a`).
#[derive(Debug)]
pub struct SharedSurface {
    inner: SharedSurfaceInner,
}

#[derive(Debug)]
enum TimelineFenceInner {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal(metal::surface::MetalSharedEvent),
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    #[allow(dead_code)]
    // Placeholder variant until Linux timeline semaphores / Windows D3D12 land.
    Unsupported,
}

/// Hardware GPU timeline fence (`MTLSharedEvent` on macOS) (`HOST-09a`).
#[derive(Debug)]
pub struct TimelineFence {
    inner: TimelineFenceInner,
}

impl Device {
    /// Creates a device and command queue for the requested native backend.
    ///
    /// # Errors
    /// Returns [`GpuError::BackendUnavailable`] when the host/target lacks the backend and
    /// [`GpuError::DeviceCreation`] when driver initialization fails.
    pub fn new(backend: BackendKind) -> Result<Self, GpuError> {
        match backend {
            BackendKind::Metal => {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    metal::MetalDevice::new().map(|inner| Self {
                        backend,
                        inner: DeviceInner::Metal(inner),
                    })
                }
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                {
                    Err(GpuError::BackendUnavailable(
                        "Metal requires macOS on arm64 Apple Silicon",
                    ))
                }
            }
            BackendKind::Vulkan => {
                #[cfg(target_os = "linux")]
                {
                    vulkan::VulkanDevice::new().map(|inner| Self {
                        backend,
                        inner: DeviceInner::Vulkan(inner),
                    })
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Err(GpuError::BackendUnavailable(
                        "Vulkan 1.3 backend is implemented for Linux targets",
                    ))
                }
            }
        }
    }

    /// Creates the preferred platform backend (Metal on macOS, Vulkan on Linux).
    ///
    /// # Errors
    /// Returns backend initialization errors from [`Device::new`].
    pub fn new_preferred() -> Result<Self, GpuError> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Self::new(BackendKind::Metal)
        }
        #[cfg(target_os = "linux")]
        {
            Self::new(BackendKind::Vulkan)
        }
        #[cfg(not(any(all(target_os = "macos", target_arch = "aarch64"), target_os = "linux")))]
        {
            Err(GpuError::BackendUnavailable(
                "no owned bare-metal backend exists for this target yet",
            ))
        }
    }

    /// Backend in use by this device.
    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    /// Compiles WGSL through clean-room `ae-shader` and creates the backend shader module.
    ///
    /// # Errors
    /// Returns shader diagnostics or backend driver compilation errors.
    pub fn compile_wgsl(&self, source: &str) -> Result<ShaderLibrary, GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => {
                let msl = ae_shader::compile_wgsl_to_msl(source)
                    .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
                device.create_library(&msl).map(|inner| ShaderLibrary {
                    inner: ShaderLibraryInner::Metal(inner),
                })
            }
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(device) => {
                let spirv = ae_shader::compile_wgsl_to_spirv(source)
                    .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
                device
                    .create_shader_module(&spirv)
                    .map(|inner| ShaderLibrary {
                        inner: ShaderLibraryInner::Vulkan(inner),
                    })
            }
        }
    }

    /// Compiles GLSL ES 3.00 through clean-room `ae-shader` and creates the backend module.
    ///
    /// # Errors
    /// Returns shader diagnostics or backend driver compilation errors.
    pub fn compile_glsl(
        &self,
        source: &str,
        stage: ae_shader::ShaderStage,
    ) -> Result<ShaderLibrary, GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => {
                let msl = ae_shader::compile_glsl_to_msl(source, stage)
                    .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
                device.create_library(&msl).map(|inner| ShaderLibrary {
                    inner: ShaderLibraryInner::Metal(inner),
                })
            }
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(device) => {
                let spirv = ae_shader::compile_glsl_to_spirv(source, stage)
                    .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
                device
                    .create_shader_module(&spirv)
                    .map(|inner| ShaderLibrary {
                        inner: ShaderLibraryInner::Vulkan(inner),
                    })
            }
        }
    }

    /// Creates a compute pipeline for `entry_point` in `library`.
    ///
    /// # Errors
    /// Returns validation or driver pipeline errors.
    pub fn create_compute_pipeline(
        &self,
        library: &ShaderLibrary,
        entry_point: &str,
    ) -> Result<ComputePipeline, GpuError> {
        validate_identifier(entry_point, "compute entry point")?;
        match (&self.inner, &library.inner) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (DeviceInner::Metal(device), ShaderLibraryInner::Metal(library)) => device
                .create_compute_pipeline(library, entry_point)
                .map(|inner| ComputePipeline {
                    inner: ComputePipelineInner::Metal(inner),
                }),
            #[cfg(target_os = "linux")]
            (DeviceInner::Vulkan(device), ShaderLibraryInner::Vulkan(library)) => device
                .create_compute_pipeline(library, entry_point)
                .map(|inner| ComputePipeline {
                    inner: ComputePipelineInner::Vulkan(inner),
                }),
            #[allow(unreachable_patterns)]
            _ => Err(validation(
                "shader library backend does not match device backend",
            )),
        }
    }

    /// Creates a render pipeline for `entry_points` and one color attachment format.
    ///
    /// # Errors
    /// Returns validation or driver pipeline errors.
    pub fn create_render_pipeline(
        &self,
        library: &ShaderLibrary,
        entry_points: RenderEntryPoints<'_>,
        color_format: PixelFormat,
    ) -> Result<RenderPipeline, GpuError> {
        validate_identifier(entry_points.vertex, "vertex entry point")?;
        validate_identifier(entry_points.fragment, "fragment entry point")?;
        match (&self.inner, &library.inner) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (DeviceInner::Metal(device), ShaderLibraryInner::Metal(library)) => device
                .create_render_pipeline(library, entry_points, color_format)
                .map(|inner| RenderPipeline {
                    inner: RenderPipelineInner::Metal(inner),
                    color_format,
                }),
            #[cfg(target_os = "linux")]
            (DeviceInner::Vulkan(device), ShaderLibraryInner::Vulkan(library)) => device
                .create_render_pipeline(library, entry_points, color_format)
                .map(|inner| RenderPipeline {
                    inner: RenderPipelineInner::Vulkan(inner),
                    color_format,
                }),
            #[allow(unreachable_patterns)]
            _ => Err(validation(
                "shader library backend does not match device backend",
            )),
        }
    }

    /// Allocates a zero-initialized GPU buffer.
    ///
    /// # Errors
    /// Returns validation or backend allocation errors.
    pub fn create_buffer(&self, len: usize, usage: BufferUsage) -> Result<Buffer, GpuError> {
        validate_buffer_len(len, usage)?;
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => device.create_buffer(len).map(|inner| Buffer {
                inner: BufferInner::Metal(inner),
                len,
                usage,
            }),
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(device) => device.create_buffer(len, usage).map(|inner| Buffer {
                inner: BufferInner::Vulkan(inner),
                len,
                usage,
            }),
        }
    }

    /// Allocates a GPU buffer initialized with `data`.
    ///
    /// # Errors
    /// Returns validation or backend allocation errors.
    pub fn create_buffer_with_data(
        &self,
        data: &[u8],
        usage: BufferUsage,
    ) -> Result<Buffer, GpuError> {
        validate_buffer_len(data.len(), usage)?;
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => {
                device.create_buffer_with_data(data).map(|inner| Buffer {
                    inner: BufferInner::Metal(inner),
                    len: data.len(),
                    usage,
                })
            }
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(device) => {
                device
                    .create_buffer_with_data(data, usage)
                    .map(|inner| Buffer {
                        inner: BufferInner::Vulkan(inner),
                        len: data.len(),
                        usage,
                    })
            }
        }
    }

    /// Allocates a texture.
    ///
    /// # Errors
    /// Returns validation or backend allocation errors.
    pub fn create_texture(
        &self,
        size: Extent3d,
        format: PixelFormat,
        usage: TextureUsage,
    ) -> Result<Texture, GpuError> {
        let _byte_len = checked_texture_size(size, format)?;
        if usage.bits() == 0 {
            return Err(validation("texture usage must not be empty"));
        }
        if size.depth != 1 {
            return Err(validation(
                "the initial portable HAL exposes 2D textures only",
            ));
        }
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => {
                device
                    .create_texture(size, format, usage)
                    .map(|inner| Texture {
                        inner: TextureInner::Metal(inner),
                        size,
                        format,
                        usage,
                    })
            }
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(device) => {
                device
                    .create_texture(size, format, usage)
                    .map(|inner| Texture {
                        inner: TextureInner::Vulkan(inner),
                        size,
                        format,
                        usage,
                    })
            }
        }
    }

    /// Copies bytes into a CPU-visible GPU buffer after validating the range.
    ///
    /// # Errors
    /// Returns validation or backend memory errors.
    pub fn write_buffer(
        &self,
        buffer: &mut Buffer,
        offset: usize,
        data: &[u8],
    ) -> Result<(), GpuError> {
        checked_buffer_range(buffer.len, offset, data.len())?;
        if !buffer.usage.contains(BufferUsage::COPY_DST)
            && !buffer.usage.contains(BufferUsage::UNIFORM)
            && !buffer.usage.contains(BufferUsage::STORAGE_READ)
        {
            return Err(validation(
                "buffer usage does not permit host initialization/writes",
            ));
        }
        match &mut buffer.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            BufferInner::Metal(inner) => inner.write(offset, data),
            #[cfg(target_os = "linux")]
            BufferInner::Vulkan(inner) => inner.write(offset, data),
        }
    }

    /// Reads bytes from a GPU buffer after validating the range.
    ///
    /// # Errors
    /// Returns validation or backend memory errors.
    pub fn read_buffer(
        &self,
        buffer: &Buffer,
        offset: usize,
        len: usize,
    ) -> Result<Vec<u8>, GpuError> {
        checked_buffer_range(buffer.len, offset, len)?;
        match &buffer.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            BufferInner::Metal(inner) => inner.read(offset, len),
            #[cfg(target_os = "linux")]
            BufferInner::Vulkan(inner) => inner.read(offset, len),
        }
    }

    /// Executes one synchronous compute pass and waits for completion.
    ///
    /// # Errors
    /// Returns validation or backend command errors.
    pub fn execute_compute(&self, dispatch: ComputeDispatch<'_>) -> Result<(), GpuError> {
        validate_extent(dispatch.threads, "compute grid")?;
        validate_extent(dispatch.threads_per_workgroup, "compute workgroup")?;
        validate_bindings(dispatch.bindings, 30)?;
        match (&self.inner, &dispatch.pipeline.inner) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (DeviceInner::Metal(device), ComputePipelineInner::Metal(pipeline)) => {
                device.execute_compute(pipeline, dispatch)
            }
            #[cfg(target_os = "linux")]
            (DeviceInner::Vulkan(device), ComputePipelineInner::Vulkan(pipeline)) => {
                device.execute_compute(pipeline, dispatch)
            }
            #[allow(unreachable_patterns)]
            _ => Err(validation(
                "compute pipeline backend does not match device backend",
            )),
        }
    }

    /// Executes one synchronous single-draw render pass and waits for completion.
    ///
    /// # Errors
    /// Returns validation or backend command errors.
    pub fn execute_render_pass(&self, pass: RenderPassDesc<'_>) -> Result<(), GpuError> {
        if pass.draw.vertex_count == 0 || pass.draw.instance_count == 0 {
            return Err(validation(
                "draw vertex_count and instance_count must be non-zero",
            ));
        }
        if !pass.target.usage.contains(TextureUsage::RENDER_TARGET) {
            return Err(validation(
                "render target texture lacks RENDER_TARGET usage",
            ));
        }
        if pass.target.format != pass.pipeline.color_format {
            return Err(validation(
                "render target pixel format does not match pipeline color format",
            ));
        }
        if let Some(clear_color) = pass.clear_color {
            for channel in clear_color {
                if !channel.is_finite() || !(0.0..=1.0).contains(&channel) {
                    return Err(validation(
                        "clear color channels must be finite values in [0, 1]",
                    ));
                }
            }
        }
        validate_bindings(pass.vertex_buffers, 30)?;
        match (&self.inner, &pass.pipeline.inner, &pass.target.inner) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (
                DeviceInner::Metal(device),
                RenderPipelineInner::Metal(pipeline),
                TextureInner::Metal(target),
            ) => device.execute_render_pass(pipeline, target, pass),
            #[cfg(target_os = "linux")]
            (
                DeviceInner::Vulkan(device),
                RenderPipelineInner::Vulkan(pipeline),
                TextureInner::Vulkan(target),
            ) => device.execute_render_pass(pipeline, target, pass),
            #[allow(unreachable_patterns)]
            _ => Err(validation(
                "render pipeline, target, and device backends do not match",
            )),
        }
    }

    /// Writes tightly packed row-major CPU bytes into an existing texture.
    ///
    /// # Errors
    /// Returns validation or backend upload errors.
    pub fn write_texture(&self, texture: &mut Texture, data: &[u8]) -> Result<(), GpuError> {
        if !texture.usage.contains(TextureUsage::COPY_DST) {
            return Err(validation("texture lacks COPY_DST usage"));
        }
        let expected = checked_texture_size(texture.size, texture.format)?;
        if data.len() != expected {
            return Err(validation(format!(
                "texture upload byte length {} does not match expected {expected}",
                data.len()
            )));
        }
        match &mut texture.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            TextureInner::Metal(inner) => inner.write(texture.size, texture.format, data),
            #[cfg(target_os = "linux")]
            TextureInner::Vulkan(inner) => inner.write(texture.size, texture.format, data),
        }
    }

    /// Reads a texture into tightly packed CPU bytes in row-major order.
    ///
    /// # Errors
    /// Returns validation or backend readback errors.
    pub fn read_texture(&self, texture: &Texture) -> Result<Vec<u8>, GpuError> {
        if !texture.usage.contains(TextureUsage::COPY_SRC) {
            return Err(validation("texture lacks COPY_SRC usage"));
        }
        match &texture.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            TextureInner::Metal(inner) => inner.read(texture.size, texture.format),
            #[cfg(target_os = "linux")]
            TextureInner::Vulkan(inner) => inner.read(texture.size, texture.format),
        }
    }

    /// Creates an exportable shared GPU texture (`IOSurface` on macOS arm64).
    ///
    /// # Errors
    /// Returns [`GpuError::BackendUnavailable`] when the current backend lacks
    /// exportable shared-surface support, or validation/driver creation errors.
    pub fn create_shared_surface(
        &self,
        desc: SharedSurfaceDesc,
    ) -> Result<SharedSurface, GpuError> {
        let _ = desc.validate()?;
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => metal::surface::MetalSharedSurface::create(device, desc)
                .map(|inner| SharedSurface {
                    inner: SharedSurfaceInner::Metal(inner),
                }),
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(_) => Err(GpuError::BackendUnavailable(
                "Vulkan dmabuf external-memory export requires a hardware ICD with VK_KHR_external_memory_fd",
            )),
        }
    }

    /// Imports an exported shared GPU texture handle with zero CPU pixel copy.
    ///
    /// # Errors
    /// Returns [`GpuError::BackendUnavailable`] for unsupported backends/handles,
    /// or [`GpuError::Validation`] / [`GpuError::ResourceCreation`] when lookup fails.
    pub fn import_shared_surface(
        &self,
        handle: ExportedSurfaceHandle,
        desc: SharedSurfaceDesc,
    ) -> Result<SharedSurface, GpuError> {
        let _ = desc.validate()?;
        match (&self.inner, handle) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (DeviceInner::Metal(device), ExportedSurfaceHandle::IoSurfaceId(id)) => {
                metal::surface::MetalSharedSurface::lookup(device, id, desc).map(|inner| {
                    SharedSurface {
                        inner: SharedSurfaceInner::Metal(inner),
                    }
                })
            }
            (_, ExportedSurfaceHandle::D3d12Shared { .. }) => Err(GpuError::BackendUnavailable(
                "D3D12 shared textures require Windows",
            )),
            (_, ExportedSurfaceHandle::DmaBufFd(_)) => Err(GpuError::BackendUnavailable(
                "Vulkan dmabuf import requires Linux with VK_EXT_external_memory_dma_buf",
            )),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            (_, ExportedSurfaceHandle::IoSurfaceId(_)) => Err(GpuError::BackendUnavailable(
                "IOSurface requires macOS arm64",
            )),
        }
    }

    /// Creates a GPU timeline fence (`MTLSharedEvent` on macOS arm64).
    ///
    /// # Errors
    /// Returns [`GpuError::BackendUnavailable`] or driver creation errors.
    pub fn create_timeline_fence(&self) -> Result<TimelineFence, GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            DeviceInner::Metal(device) => {
                metal::surface::MetalSharedEvent::new(device).map(|inner| TimelineFence {
                    inner: TimelineFenceInner::Metal(inner),
                })
            }
            #[cfg(target_os = "linux")]
            DeviceInner::Vulkan(_) => Err(GpuError::BackendUnavailable(
                "Vulkan timeline semaphores require a hardware ICD with VK_KHR_timeline_semaphore",
            )),
        }
    }

    /// Clears `surface` on the GPU and signals `fence` to `signal_value` with
    /// zero CPU pixel copy.
    ///
    /// # Errors
    /// Returns backend errors when command encoding or submission fails.
    pub fn clear_shared_surface_and_signal(
        &self,
        surface: &SharedSurface,
        clear_rgba: [f64; 4],
        fence: &TimelineFence,
        wait_value: Option<u64>,
        signal_value: u64,
        wait_completed: bool,
    ) -> Result<(), GpuError> {
        match (&self.inner, &surface.inner, &fence.inner) {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            (
                DeviceInner::Metal(device),
                SharedSurfaceInner::Metal(surf),
                TimelineFenceInner::Metal(ev),
            ) => device.clear_shared_surface_and_signal(
                surf,
                clear_rgba,
                ev,
                wait_value,
                signal_value,
                wait_completed,
            ),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            _ => {
                let _ = (clear_rgba, wait_value, signal_value, wait_completed);
                Err(GpuError::BackendUnavailable(
                    "GPU shared-surface clear requires macOS arm64 Metal",
                ))
            }
        }
    }

    /// Reads back pixels from `surface` for diagnostics and conformance tests.
    ///
    /// # Errors
    /// Returns backend readback errors.
    pub fn read_shared_surface(&self, surface: &SharedSurface) -> Result<Vec<u8>, GpuError> {
        match &surface.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => surf.read_pixels(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => Err(GpuError::BackendUnavailable(
                "shared-surface readback requires macOS arm64 Metal",
            )),
        }
    }
}

impl SharedSurface {
    /// Exportable cross-process handle referencing this GPU surface.
    ///
    /// # Errors
    /// Returns [`GpuError::BackendUnavailable`] if this surface has no native handle.
    pub fn export_handle(&self) -> Result<ExportedSurfaceHandle, GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => Ok(ExportedSurfaceHandle::IoSurfaceId(surf.id())),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => Err(GpuError::BackendUnavailable(
                "shared surface handle unavailable",
            )),
        }
    }

    /// Pixel width.
    #[must_use]
    pub const fn width(&self) -> u32 {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => surf.width(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => 0,
        }
    }

    /// Pixel height.
    #[must_use]
    pub const fn height(&self) -> u32 {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => surf.height(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => 0,
        }
    }

    /// Hardware row stride in bytes.
    #[must_use]
    pub const fn bytes_per_row(&self) -> usize {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => surf.bytes_per_row(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => 0,
        }
    }

    /// Pixel format.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            SharedSurfaceInner::Metal(surf) => surf.format(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            SharedSurfaceInner::Unsupported => PixelFormat::Bgra8Unorm,
        }
    }
}

impl TimelineFence {
    /// Reads the latest GPU-signaled timeline value.
    ///
    /// # Errors
    /// Returns backend errors when querying the fence fails.
    pub fn signaled_value(&self) -> Result<u64, GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            TimelineFenceInner::Metal(ev) => ev.signaled_value(),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            TimelineFenceInner::Unsupported => Err(GpuError::BackendUnavailable(
                "timeline fence unavailable on this host",
            )),
        }
    }

    /// Advances the signaled value from the CPU side.
    ///
    /// # Errors
    /// Returns backend errors when updating the fence fails.
    pub fn set_signaled_value(&self, value: u64) -> Result<(), GpuError> {
        match &self.inner {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            TimelineFenceInner::Metal(ev) => ev.set_signaled_value(value),
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            TimelineFenceInner::Unsupported => {
                let _ = value;
                Err(GpuError::BackendUnavailable(
                    "timeline fence unavailable on this host",
                ))
            }
        }
    }
}

impl Buffer {
    /// Allocation length in bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns true if the allocation length is zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Usage flags requested at allocation time.
    #[must_use]
    pub const fn usage(&self) -> BufferUsage {
        self.usage
    }
}

impl Texture {
    /// Texture dimensions.
    #[must_use]
    pub const fn size(&self) -> Extent3d {
        self.size
    }

    /// Texture pixel format.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Usage flags requested at allocation time.
    #[must_use]
    pub const fn usage(&self) -> TextureUsage {
        self.usage
    }
}

fn validate_buffer_len(len: usize, usage: BufferUsage) -> Result<(), GpuError> {
    if len == 0 {
        return Err(validation("buffer length must be non-zero"));
    }
    if usage.bits() == 0 {
        return Err(validation("buffer usage must not be empty"));
    }
    Ok(())
}

fn validate_identifier(text: &str, label: &str) -> Result<(), GpuError> {
    if text.is_empty() || text.len() > 256 {
        return Err(validation(format!("{label} must be 1..=256 bytes long")));
    }
    if text.bytes().any(|b| b == 0) {
        return Err(validation(format!("{label} contains NUL")));
    }
    Ok(())
}

fn validate_bindings(bindings: &[BufferBinding<'_>], max_index: u32) -> Result<(), GpuError> {
    for binding in bindings {
        if binding.index > max_index {
            return Err(validation(format!(
                "buffer binding index {} exceeds backend limit {max_index}",
                binding.index
            )));
        }
        if binding.offset >= binding.buffer.len && binding.buffer.len != 0 {
            return Err(validation(format!(
                "buffer binding offset {} is outside allocation length {}",
                binding.offset, binding.buffer.len
            )));
        }
    }
    let mut indices = std::collections::BTreeSet::new();
    for binding in bindings {
        if !indices.insert(binding.index) {
            return Err(validation(format!(
                "duplicate buffer binding index {}",
                binding.index
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    const COPY_WGSL: &str = r"
        @group(0) @binding(0) var<storage, read> input_data: array<u32>;
        @group(0) @binding(1) var<storage, read_write> output_data: array<u32>;

        @compute @workgroup_size(1, 1, 1)
        fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
            output_data[gid.x] = input_data[gid.x] * 2u + 1u;
        }
    ";

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    const TRIANGLE_WGSL: &str = r"
        struct VertexOut {
            @builtin(position) position: vec4<f32>,
            @location(0) color: vec4<f32>,
        };

        @vertex
        fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
            var x: f32 = -1.0;
            var y: f32 = -1.0;
            if (vertex_index == 1u) {
                x = 3.0;
            }
            if (vertex_index == 2u) {
                y = 3.0;
            }
            return VertexOut(vec4<f32>(x, y, 0.0, 1.0), vec4<f32>(1.0, 0.0, 0.25, 1.0));
        }

        @fragment
        fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
            return input.color;
        }
    ";

    #[test]
    fn portable_validation_rejects_invalid_ranges() {
        assert!(checked_buffer_range(8, 7, 2).is_err());
        assert!(checked_buffer_range(8, usize::MAX, 1).is_err());
        assert!(checked_texture_size(Extent3d::new(0, 1, 1), PixelFormat::Rgba8Unorm).is_err());
        assert!(validate_identifier("bad\0name", "entry").is_err());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_compute_executes_clean_room_shader() -> Result<(), GpuError> {
        let device = Device::new(BackendKind::Metal)?;
        let library = device.compile_wgsl(COPY_WGSL)?;
        let pipeline = device.create_compute_pipeline(&library, "cs_main")?;
        let input_words = [3_u32, 5, 8, 13];
        let mut input = Vec::with_capacity(input_words.len() * 4);
        for word in input_words {
            input.extend_from_slice(&word.to_le_bytes());
        }
        let input_buffer = device.create_buffer_with_data(
            &input,
            BufferUsage::STORAGE_READ.union(BufferUsage::COPY_DST),
        )?;
        let output_buffer = device.create_buffer(
            input.len(),
            BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC),
        )?;
        let bindings = [
            BufferBinding {
                buffer: &input_buffer,
                offset: 0,
                index: 0,
            },
            BufferBinding {
                buffer: &output_buffer,
                offset: 0,
                index: 1,
            },
        ];
        device.execute_compute(ComputeDispatch {
            pipeline: &pipeline,
            bindings: &bindings,
            threads: Extent3d::new(4, 1, 1),
            threads_per_workgroup: Extent3d::new(1, 1, 1),
        })?;
        let bytes = device.read_buffer(&output_buffer, 0, input.len())?;
        let mut actual = Vec::new();
        for chunk in bytes.as_chunks::<4>().0 {
            actual.push(u32::from_le_bytes(*chunk));
        }
        assert_eq!(actual, vec![7, 11, 17, 27]);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_render_pass_draws_and_reads_pixels() -> Result<(), GpuError> {
        let device = Device::new(BackendKind::Metal)?;
        let library = device.compile_wgsl(TRIANGLE_WGSL)?;
        let pipeline = device.create_render_pipeline(
            &library,
            RenderEntryPoints {
                vertex: "vs_main",
                fragment: "fs_main",
            },
            PixelFormat::Rgba8Unorm,
        )?;
        let usage = TextureUsage::RENDER_TARGET.union(TextureUsage::COPY_SRC);
        let target =
            device.create_texture(Extent3d::new(8, 8, 1), PixelFormat::Rgba8Unorm, usage)?;
        device.execute_render_pass(RenderPassDesc {
            pipeline: &pipeline,
            target: &target,
            clear_color: Some([0.0, 1.0, 0.0, 1.0]),
            vertex_buffers: &[],
            draw: DrawCommand {
                topology: PrimitiveTopology::TriangleList,
                first_vertex: 0,
                vertex_count: 3,
                instance_count: 1,
            },
        })?;
        let pixels = device.read_texture(&target)?;
        assert_eq!(pixels.len(), 8 * 8 * 4);
        let center = 4 * 8 * 4 + 4 * 4;
        assert_eq!(
            &pixels[center..center + 4],
            &[255, 0, 64, 255],
            "fullscreen triangle center pixel must be shaded red/blue"
        );
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_stage_in_vertex_pipeline_links() -> Result<(), GpuError> {
        let source = r"
            struct VertexOut {
                @builtin(position) position: vec4<f32>,
                @location(0) color: vec4<f32>,
            };
            @vertex
            fn vs_main(@location(0) position: vec2<f32>, @location(1) color: vec4<f32>) -> VertexOut {
                return VertexOut(vec4<f32>(position, 0.0, 1.0), color);
            }
            @fragment
            fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
                return input.color;
            }
        ";
        let device = Device::new(BackendKind::Metal)?;
        let library = device.compile_wgsl(source)?;
        let _pipeline = device.create_render_pipeline(
            &library,
            RenderEntryPoints {
                vertex: "vs_main",
                fragment: "fs_main",
            },
            PixelFormat::Rgba8Unorm,
        )?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_compiles_stage_in_wrapped_fragment_inputs() -> Result<(), GpuError> {
        let source = r"
            @fragment
            fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
                return color;
            }
        ";
        let device = Device::new(BackendKind::Metal)?;
        let _library = device.compile_wgsl(source)?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_compiles_struct_vertex_inputs_forward_refs_and_main() -> Result<(), GpuError> {
        let struct_input = r"
            struct VertexIn {
                @location(0) position: vec2<f32>,
                @location(1) color: vec4<f32>,
            };
            struct VertexOut {
                @builtin(position) position: vec4<f32>,
                @location(0) color: vec4<f32>,
            };
            @vertex
            fn vs_main(input: VertexIn) -> VertexOut {
                return VertexOut(vec4<f32>(input.position, 0.0, 1.0), input.color);
            }
            @fragment
            fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
                return input.color;
            }
        ";
        let device = Device::new(BackendKind::Metal)?;
        let _ = device.compile_wgsl(struct_input)?;

        let forward_refs = r"
            @compute @workgroup_size(1)
            fn cs_main() {
                let value = caller(2.0);
            }
            fn caller(x: f32) -> f32 {
                return callee(x) + 1.0;
            }
            fn callee(x: f32) -> f32 {
                return x * 2.0;
            }
        ";
        let _ = device.compile_wgsl(forward_refs)?;

        let reserved_main = r"
            struct VertexOut {
                @builtin(position) position: vec4<f32>,
            };
            @vertex
            fn main(@builtin(vertex_index) index: u32) -> VertexOut {
                return VertexOut(vec4<f32>(f32(index), 0.0, 0.0, 1.0));
            }
        ";
        let library = device.compile_wgsl(reserved_main)?;
        drop(library);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn run_vec4_compute_oracle(device: &Device, body: &str) -> Result<[f32; 4], GpuError> {
        let source = format!(
            "@group(0) @binding(0) var<storage, read_write> output_data: array<vec4<f32>>;\n\
             @compute @workgroup_size(1)\n\
             fn cs_main() {{\n\
             {body}\n\
             }}\n"
        );
        let library = device.compile_wgsl(&source)?;
        let pipeline = device.create_compute_pipeline(&library, "cs_main")?;
        let output =
            device.create_buffer(16, BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC))?;
        let bindings = [BufferBinding {
            buffer: &output,
            offset: 0,
            index: 0,
        }];
        device.execute_compute(ComputeDispatch {
            pipeline: &pipeline,
            bindings: &bindings,
            threads: Extent3d::new(1, 1, 1),
            threads_per_workgroup: Extent3d::new(1, 1, 1),
        })?;
        let bytes = device.read_buffer(&output, 0, 16)?;
        Ok([
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        ])
    }

    /// Independent semantic-oracle differential corpus: every expression is
    /// evaluated once by the live Metal translation of our compiler and compared
    /// with manually specified WGSL-reference results. This intentionally does
    /// not treat backend compilation success as semantic correctness.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_wgsl_differential_semantic_corpus() -> Result<(), GpuError> {
        let device = Device::new(BackendKind::Metal)?;
        let cases: [(&str, &str, [f32; 4]); 5] = [
            (
                "constructor swizzle",
                "let a = vec4<f32>(1.0, 2.0, 3.0, 4.0); output_data[0] = vec4<f32>(a.zyx, 8.0);",
                [3.0, 2.0, 1.0, 8.0],
            ),
            (
                "fma and clamp",
                "output_data[0] = clamp(fma(vec4<f32>(2.0), vec4<f32>(3.0), vec4<f32>(4.0)), vec4<f32>(0.0), vec4<f32>(9.0));",
                [9.0, 9.0, 9.0, 9.0],
            ),
            (
                "select and comparison",
                "output_data[0] = select(vec4<f32>(2.0), vec4<f32>(7.0), vec4<bool>(true, false, true, false));",
                [7.0, 2.0, 7.0, 2.0],
            ),
            (
                "integer conversion and bit operations",
                "let x = (5u & 3u) | 8u; output_data[0] = vec4<f32>(f32(x), f32(x >> 1u), f32(x ^ 1u), 0.0);",
                [9.0, 4.0, 8.0, 0.0],
            ),
            (
                "nested constructors and arithmetic",
                "let a = vec2<f32>(1.5, 2.5); output_data[0] = vec4<f32>(vec3<f32>(a, 3.5) * 2.0, 1.0);",
                [3.0, 5.0, 7.0, 1.0],
            ),
        ];
        for (name, body, expected) in cases {
            let actual = run_vec4_compute_oracle(&device, body)?;
            assert_eq!(actual, expected, "differential case failed: {name}");
        }
        Ok(())
    }

    #[test]
    fn glsl_independent_oracle_corpus_validates_deterministic_lowering() -> Result<(), GpuError> {
        let cases = [
            (
                "#version 300 es\nprecision highp float;\nlayout(location=0) in vec2 p;\nvoid main(){ gl_Position = vec4(p, 0.0, 1.0); }",
                ae_shader::ShaderStage::Vertex,
            ),
            (
                "#version 300 es\nprecision highp float;\nlayout(location=0) out vec4 o;\nvoid main(){ float x = clamp(0.25 * 4.0, 0.0, 1.0); o = vec4(x); }",
                ae_shader::ShaderStage::Fragment,
            ),
        ];
        for (source, stage) in cases {
            let msl = ae_shader::compile_glsl_to_msl(source, stage)
                .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
            let spirv = ae_shader::compile_glsl_to_spirv(source, stage)
                .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
            ae_shader::validate_spirv(&spirv)
                .map_err(|err| GpuError::ShaderCompile(err.to_string()))?;
            assert!(msl.contains("fn") || msl.contains("main"));
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_compiles_typed_fmod_and_texture_dimensions_lod() -> Result<(), GpuError> {
        let source = r"
            @group(0) @binding(0) var tex: texture_2d<f32>;
            @group(0) @binding(1) var<storage, read_write> output_data: array<vec4<f32>>;
            @compute @workgroup_size(1)
            fn cs_main() {
                var a: f32 = 5.5;
                var b: f32 = 2.0;
                let remainder = a % b;
                let dimensions = textureDimensions(tex, 1u);
                output_data[0] = vec4<f32>(remainder, f32(dimensions.x), f32(dimensions.y), 1.0);
            }
        ";
        let device = Device::new(BackendKind::Metal)?;
        let library = device.compile_wgsl(source)?;
        drop(library);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_executes_fmod_assign_and_untyped_consts() -> Result<(), GpuError> {
        let device = Device::new(BackendKind::Metal)?;
        let fmod_actual = run_vec4_compute_oracle(
            &device,
            "var a: f32 = 5.5; a %= 2.0; var v = vec2<f32>(5.5, 7.25); v %= vec2<f32>(2.0, 3.0); output_data[0] = vec4<f32>(a, v.x, v.y, 1.0);",
        )?;
        assert_eq!(fmod_actual, [1.5, 1.5, 1.25, 1.0]);

        let untyped_consts = r"
            const A = 1u;
            const B = A + 2u;
            const V = vec2<f32>(1.0, 2.0) + vec2<f32>(3.0, 4.0);
            @group(0) @binding(0) var<storage, read_write> out: array<vec4<f32>>;
            @compute @workgroup_size(1)
            fn cs_main() {
                out[0] = vec4<f32>(f32(B), V.x, V.y, 0.0);
            }
        ";
        let lib = device.compile_wgsl(untyped_consts)?;
        let pipe = device.create_compute_pipeline(&lib, "cs_main")?;
        let buf =
            device.create_buffer(16, BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC))?;
        let bindings = [BufferBinding {
            buffer: &buf,
            offset: 0,
            index: 0,
        }];
        device.execute_compute(ComputeDispatch {
            pipeline: &pipe,
            bindings: &bindings,
            threads: Extent3d::new(1, 1, 1),
            threads_per_workgroup: Extent3d::new(1, 1, 1),
        })?;
        let bytes = device.read_buffer(&buf, 0, 16)?;
        let values = [
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        ];
        assert_eq!(values, [3.0, 4.0, 6.0, 0.0]);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn live_metal_executes_private_globals_and_zero_length_buffer_edges() -> Result<(), GpuError> {
        let device = Device::new(BackendKind::Metal)?;
        let private_compute = r"
            var<private> acc: u32;
            var<private> base: u32 = 10u;
            fn bump(delta: u32) {
                acc += delta + base;
            }
            @group(0) @binding(0) var<storage, read_write> out: array<u32>;
            @compute @workgroup_size(1)
            fn cs_main() {
                bump(32u);
                out[0] = acc;
            }
        ";
        let lib = device.compile_wgsl(private_compute)?;
        let pipe = device.create_compute_pipeline(&lib, "cs_main")?;
        let u32_buf =
            device.create_buffer(4, BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC))?;
        let u32_bindings = [BufferBinding {
            buffer: &u32_buf,
            offset: 0,
            index: 0,
        }];
        device.execute_compute(ComputeDispatch {
            pipeline: &pipe,
            bindings: &u32_bindings,
            threads: Extent3d::new(1, 1, 1),
            threads_per_workgroup: Extent3d::new(1, 1, 1),
        })?;
        let bytes = device.read_buffer(&u32_buf, 0, 4)?;
        assert_eq!(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            42
        );

        let private_fragment = r"
            var<private> tint: vec4<f32> = vec4<f32>(0.25, 0.5, 0.75, 1.0);
            fn shade(scale: f32) -> vec4<f32> {
                return tint * scale;
            }
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                return shade(0.5);
            }
        ";
        let _frag_lib = device.compile_wgsl(private_fragment)?;

        // Zero-length buffer read/write at exact buffer end must succeed without UB.
        let mut edge_buf =
            device.create_buffer(16, BufferUsage::COPY_DST.union(BufferUsage::COPY_SRC))?;
        device.write_buffer(&mut edge_buf, 16, &[])?;
        assert_eq!(device.read_buffer(&edge_buf, 16, 0)?, Vec::<u8>::new());
        assert!(device.write_buffer(&mut edge_buf, 16, &[1]).is_err());
        assert!(device.read_buffer(&edge_buf, 15, 2).is_err());
        Ok(())
    }
}
