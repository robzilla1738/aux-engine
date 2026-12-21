#![forbid(unsafe_code)]

//! WebGPU device limits, validation, error scopes, and compute WGSL checks.
//!
//! Spec: W3C WebGPU §3.4 (device lifecycle and error scopes), §3.6 (adapter
//! limits and features), §5.3 (buffer descriptors), §5.5 (queue write and
//! buffer copies), §15 (compute dispatch limits), and WGSL §10 (`@workgroup_size`).
//! When `ae-gpu`'s existing safe HAL can create a Metal device,
//! [`dispatch_increment`] runs a single compute pass. Otherwise the shader is
//! only validated. This crate is not a complete W3C WebGPU implementation and
//! does not claim `MotionMark`, WPT, or a hardware video overlay.

use std::fmt;

use ae_gpu::{
    BackendKind, BufferBinding, BufferUsage, ComputeDispatch, Device, Extent3d, GpuError,
};
use ae_shader::{ShaderStage, parse_wgsl, validate_module};

const SHADER: &str = r"
@group(0) @binding(0) var<storage, read> input_data: array<u32>;
@group(0) @binding(1) var<storage, read_write> output_data: array<u32>;

@compute @workgroup_size(1, 1, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    output_data[gid.x] = input_data[gid.x] + 1u;
}
";

/// Result of validating the increment shader and maybe running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputeOutcome {
    /// One compute dispatch finished. Values are the output words.
    Dispatched(Vec<u32>),
    /// The shader validated, and the safe HAL cannot execute it here.
    ValidatedOnly(&'static str),
}

/// Validation or dispatch failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebGpuError {
    /// `ae-shader` rejected the module.
    Shader(String),
    /// The input slice was empty or longer than 256 words.
    Input,
    /// The HAL accepted the device but rejected the dispatch.
    Gpu(String),
    /// A limit is below the WebGPU default, above the adapter, or exceeded.
    Limit(&'static str),
    /// A descriptor, copy, texture extent, or usage failed validation.
    Validation(&'static str),
    /// An error scope was popped out of order or from an empty stack.
    State(&'static str),
    /// A requested device feature is not supported by the adapter.
    UnsupportedFeature(&'static str),
}

impl fmt::Display for WebGpuError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shader(message) => write!(formatter, "WGSL validation failed: {message}"),
            Self::Input => formatter.write_str("compute input length is out of range"),
            Self::Gpu(message) => write!(formatter, "GPU dispatch failed: {message}"),
            Self::Limit(name) => write!(formatter, "WebGPU limit exceeded: {name}"),
            Self::Validation(message) => write!(formatter, "WebGPU validation failed: {message}"),
            Self::State(message) => write!(formatter, "WebGPU state error: {message}"),
            Self::UnsupportedFeature(message) => {
                write!(formatter, "WebGPU feature unsupported: {message}")
            }
        }
    }
}

impl std::error::Error for WebGpuError {}

/// WebGPU adapter/device limits with the spec default values.
///
/// Spec: W3C WebGPU §3.6.2 (limit names and default values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// `maxTextureDimension1D`.
    pub max_texture_dimension_1d: u64,
    /// `maxTextureDimension2D`.
    pub max_texture_dimension_2d: u64,
    /// `maxTextureDimension3D`.
    pub max_texture_dimension_3d: u64,
    /// `maxTextureArrayLayers`.
    pub max_texture_array_layers: u64,
    /// `maxBindGroups`.
    pub max_bind_groups: u64,
    /// `maxBindingsPerBindGroup`.
    pub max_bindings_per_bind_group: u64,
    /// `maxDynamicUniformBuffersPerPipelineLayout`.
    pub max_dynamic_uniform_buffers_per_pipeline_layout: u64,
    /// `maxDynamicStorageBuffersPerPipelineLayout`.
    pub max_dynamic_storage_buffers_per_pipeline_layout: u64,
    /// `maxSampledTexturesPerShaderStage`.
    pub max_sampled_textures_per_shader_stage: u64,
    /// `maxSamplersPerShaderStage`.
    pub max_samplers_per_shader_stage: u64,
    /// `maxStorageBuffersPerShaderStage`.
    pub max_storage_buffers_per_shader_stage: u64,
    /// `maxStorageTexturesPerShaderStage`.
    pub max_storage_textures_per_shader_stage: u64,
    /// `maxUniformBuffersPerShaderStage`.
    pub max_uniform_buffers_per_shader_stage: u64,
    /// `maxUniformBufferBindingSize`.
    pub max_uniform_buffer_binding_size: u64,
    /// `maxStorageBufferBindingSize`.
    pub max_storage_buffer_binding_size: u64,
    /// `minUniformBufferOffsetAlignment`.
    pub min_uniform_buffer_offset_alignment: u64,
    /// `minStorageBufferOffsetAlignment`.
    pub min_storage_buffer_offset_alignment: u64,
    /// `maxVertexBuffers`.
    pub max_vertex_buffers: u64,
    /// `maxBufferSize`.
    pub max_buffer_size: u64,
    /// `maxVertexAttributes`.
    pub max_vertex_attributes: u64,
    /// `maxVertexBufferArrayStride`.
    pub max_vertex_buffer_array_stride: u64,
    /// `maxInterStageShaderVariables`.
    pub max_inter_stage_shader_variables: u64,
    /// `maxColorAttachments`.
    pub max_color_attachments: u64,
    /// `maxColorAttachmentBytesPerSample`.
    pub max_color_attachment_bytes_per_sample: u64,
    /// `maxComputeWorkgroupStorageSize`.
    pub max_compute_workgroup_storage_size: u64,
    /// `maxComputeInvocationsPerWorkgroup`.
    pub max_compute_invocations_per_workgroup: u64,
    /// `maxComputeWorkgroupSizeX`.
    pub max_compute_workgroup_size_x: u64,
    /// `maxComputeWorkgroupSizeY`.
    pub max_compute_workgroup_size_y: u64,
    /// `maxComputeWorkgroupSizeZ`.
    pub max_compute_workgroup_size_z: u64,
    /// `maxComputeWorkgroupsPerDimension`.
    pub max_compute_workgroups_per_dimension: u64,
}

macro_rules! limits_impl {
    ($($field:ident),+ $(,)?) => {
        impl Limits {
            /// The lower bounds every WebGPU adapter must support.
            pub const DEFAULT: Self = Self {
                $( $field: default_limit!($field), )+
            };

            /// Validates that every limit is at least the WebGPU default and
            /// that no buffer binding limit exceeds `maxBufferSize`.
            ///
            /// # Errors
            /// Returns [`WebGpuError::Limit`] naming the offending limit.
            pub fn validate(&self) -> Result<(), WebGpuError> {
                $( if self.$field < Self::DEFAULT.$field {
                    return Err(WebGpuError::Limit(limit_name!($field)));
                } )+
                if self.max_storage_buffer_binding_size > self.max_buffer_size {
                    return Err(WebGpuError::Limit("maxStorageBufferBindingSize"));
                }
                if self.max_uniform_buffer_binding_size > self.max_buffer_size {
                    return Err(WebGpuError::Limit("maxUniformBufferBindingSize"));
                }
                if self.min_uniform_buffer_offset_alignment == 0
                    || !self.min_uniform_buffer_offset_alignment.is_power_of_two()
                    || self.min_storage_buffer_offset_alignment == 0
                    || !self.min_storage_buffer_offset_alignment.is_power_of_two()
                {
                    return Err(WebGpuError::Limit("bufferOffsetAlignment"));
                }
                Ok(())
            }

            /// Checks that each requested limit is supported by `adapter`.
            ///
            /// # Errors
            /// Returns [`WebGpuError::Limit`] for the first field above adapter.
            pub fn check_supported_by(&self, adapter: &Self) -> Result<(), WebGpuError> {
                $( if self.$field > adapter.$field {
                    return Err(WebGpuError::Limit(limit_name!($field)));
                } )+
                Ok(())
            }

            /// Raises each field below the WebGPU default to the default.
            #[must_use]
            pub fn with_defaults(&self) -> Self {
                Self {
                    $( $field: if self.$field < Self::DEFAULT.$field {
                        Self::DEFAULT.$field
                    } else {
                        self.$field
                    }, )+
                }
            }
        }
    };
}

macro_rules! default_limit {
    (max_texture_dimension_1d) => {
        8_192
    };
    (max_texture_dimension_2d) => {
        8_192
    };
    (max_texture_dimension_3d) => {
        2_048
    };
    (max_texture_array_layers) => {
        256
    };
    (max_bind_groups) => {
        4
    };
    (max_bindings_per_bind_group) => {
        640
    };
    (max_dynamic_uniform_buffers_per_pipeline_layout) => {
        8
    };
    (max_dynamic_storage_buffers_per_pipeline_layout) => {
        4
    };
    (max_sampled_textures_per_shader_stage) => {
        16
    };
    (max_samplers_per_shader_stage) => {
        16
    };
    (max_storage_buffers_per_shader_stage) => {
        8
    };
    (max_storage_textures_per_shader_stage) => {
        4
    };
    (max_uniform_buffers_per_shader_stage) => {
        12
    };
    (max_uniform_buffer_binding_size) => {
        65_536
    };
    (max_storage_buffer_binding_size) => {
        134_217_728
    };
    (min_uniform_buffer_offset_alignment) => {
        256
    };
    (min_storage_buffer_offset_alignment) => {
        256
    };
    (max_vertex_buffers) => {
        8
    };
    (max_buffer_size) => {
        268_435_456
    };
    (max_vertex_attributes) => {
        16
    };
    (max_vertex_buffer_array_stride) => {
        2_048
    };
    (max_inter_stage_shader_variables) => {
        16
    };
    (max_color_attachments) => {
        8
    };
    (max_color_attachment_bytes_per_sample) => {
        32
    };
    (max_compute_workgroup_storage_size) => {
        16_384
    };
    (max_compute_invocations_per_workgroup) => {
        256
    };
    (max_compute_workgroup_size_x) => {
        256
    };
    (max_compute_workgroup_size_y) => {
        256
    };
    (max_compute_workgroup_size_z) => {
        64
    };
    (max_compute_workgroups_per_dimension) => {
        65_535
    };
}

macro_rules! limit_name {
    (max_texture_dimension_1d) => {
        "maxTextureDimension1D"
    };
    (max_texture_dimension_2d) => {
        "maxTextureDimension2D"
    };
    (max_texture_dimension_3d) => {
        "maxTextureDimension3D"
    };
    (max_texture_array_layers) => {
        "maxTextureArrayLayers"
    };
    (max_bind_groups) => {
        "maxBindGroups"
    };
    (max_bindings_per_bind_group) => {
        "maxBindingsPerBindGroup"
    };
    (max_dynamic_uniform_buffers_per_pipeline_layout) => {{ "maxDynamicUniformBuffersPerPipelineLayout" }};
    (max_dynamic_storage_buffers_per_pipeline_layout) => {{ "maxDynamicStorageBuffersPerPipelineLayout" }};
    (max_sampled_textures_per_shader_stage) => {
        "maxSampledTexturesPerShaderStage"
    };
    (max_samplers_per_shader_stage) => {
        "maxSamplersPerShaderStage"
    };
    (max_storage_buffers_per_shader_stage) => {
        "maxStorageBuffersPerShaderStage"
    };
    (max_storage_textures_per_shader_stage) => {
        "maxStorageTexturesPerShaderStage"
    };
    (max_uniform_buffers_per_shader_stage) => {
        "maxUniformBuffersPerShaderStage"
    };
    (max_uniform_buffer_binding_size) => {
        "maxUniformBufferBindingSize"
    };
    (max_storage_buffer_binding_size) => {
        "maxStorageBufferBindingSize"
    };
    (min_uniform_buffer_offset_alignment) => {
        "minUniformBufferOffsetAlignment"
    };
    (min_storage_buffer_offset_alignment) => {
        "minStorageBufferOffsetAlignment"
    };
    (max_vertex_buffers) => {
        "maxVertexBuffers"
    };
    (max_buffer_size) => {
        "maxBufferSize"
    };
    (max_vertex_attributes) => {
        "maxVertexAttributes"
    };
    (max_vertex_buffer_array_stride) => {
        "maxVertexBufferArrayStride"
    };
    (max_inter_stage_shader_variables) => {
        "maxInterStageShaderVariables"
    };
    (max_color_attachments) => {
        "maxColorAttachments"
    };
    (max_color_attachment_bytes_per_sample) => {
        "maxColorAttachmentBytesPerSample"
    };
    (max_compute_workgroup_storage_size) => {
        "maxComputeWorkgroupStorageSize"
    };
    (max_compute_invocations_per_workgroup) => {
        "maxComputeInvocationsPerWorkgroup"
    };
    (max_compute_workgroup_size_x) => {
        "maxComputeWorkgroupSizeX"
    };
    (max_compute_workgroup_size_y) => {
        "maxComputeWorkgroupSizeY"
    };
    (max_compute_workgroup_size_z) => {
        "maxComputeWorkgroupSizeZ"
    };
    (max_compute_workgroups_per_dimension) => {
        "maxComputeWorkgroupsPerDimension"
    };
}

limits_impl!(
    max_texture_dimension_1d,
    max_texture_dimension_2d,
    max_texture_dimension_3d,
    max_texture_array_layers,
    max_bind_groups,
    max_bindings_per_bind_group,
    max_dynamic_uniform_buffers_per_pipeline_layout,
    max_dynamic_storage_buffers_per_pipeline_layout,
    max_sampled_textures_per_shader_stage,
    max_samplers_per_shader_stage,
    max_storage_buffers_per_shader_stage,
    max_storage_textures_per_shader_stage,
    max_uniform_buffers_per_shader_stage,
    max_uniform_buffer_binding_size,
    max_storage_buffer_binding_size,
    min_uniform_buffer_offset_alignment,
    min_storage_buffer_offset_alignment,
    max_vertex_buffers,
    max_buffer_size,
    max_vertex_attributes,
    max_vertex_buffer_array_stride,
    max_inter_stage_shader_variables,
    max_color_attachments,
    max_color_attachment_bytes_per_sample,
    max_compute_workgroup_storage_size,
    max_compute_invocations_per_workgroup,
    max_compute_workgroup_size_x,
    max_compute_workgroup_size_y,
    max_compute_workgroup_size_z,
    max_compute_workgroups_per_dimension,
);

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Bitset of optional WebGPU device features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Features(u64);

impl Features {
    /// Empty feature set.
    pub const EMPTY: Self = Self(0);
    /// `depth-clip-control`.
    pub const DEPTH_CLIP_CONTROL: Self = Self(1 << 0);
    /// `depth32float-stencil8`.
    pub const DEPTH32FLOAT_STENCIL8: Self = Self(1 << 1);
    /// `texture-compression-bc`.
    pub const TEXTURE_COMPRESSION_BC: Self = Self(1 << 2);
    /// `texture-compression-etc2`.
    pub const TEXTURE_COMPRESSION_ETC2: Self = Self(1 << 3);
    /// `texture-compression-astc`.
    pub const TEXTURE_COMPRESSION_ASTC: Self = Self(1 << 4);
    /// `texture-compression-astc-hdr` (or ASTC variant indicator).
    pub const TEXTURE_COMPRESSION_ASTC_HDR: Self = Self(1 << 5);
    /// `texture-formats-tier1` 16-bit normalized formats.
    pub const TEXTURE_FORMAT_16BIT_NORM: Self = Self(1 << 6);
    /// `indirect-first-instance`.
    pub const INDIRECT_FIRST_INSTANCE: Self = Self(1 << 7);
    /// `timestamp-query`.
    pub const TIMESTAMP_QUERY: Self = Self(1 << 8);
    /// `timestamp-query-inside-passes`.
    pub const TIMESTAMP_QUERY_INSIDE_PASSES: Self = Self(1 << 9);
    /// `bgra8unorm-storage`.
    pub const BGRA8UNORM_STORAGE: Self = Self(1 << 10);
    /// `float32-filterable`.
    pub const FLOAT32_FILTERABLE: Self = Self(1 << 11);
    /// `float32-blendable`.
    pub const FLOAT32_BLENDABLE: Self = Self(1 << 12);
    /// `clip-distances` (future WGSL builtin gate).
    pub const CLIP_DISTANCES: Self = Self(1 << 13);
    /// `dual-source-blending`.
    pub const DUAL_SOURCE_BLENDING: Self = Self(1 << 14);
    /// `subgroups`.
    pub const SUBGROUPS: Self = Self(1 << 15);

    /// Union of two feature sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every bit in `other` is present.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Raw feature bits.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Validates that every requested feature is in `adapter`.
    ///
    /// # Errors
    /// Returns [`WebGpuError::UnsupportedFeature`] when a bit is missing.
    pub fn check_supported_by(self, adapter: Self) -> Result<(), WebGpuError> {
        if self.0 & !adapter.0 != 0 {
            Err(WebGpuError::UnsupportedFeature(
                "requested feature is not in adapter.features",
            ))
        } else {
            Ok(())
        }
    }
}

/// Pair of adapter limits and features used to create a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    limits: Limits,
    features: Features,
}

impl Adapter {
    /// Creates adapter capabilities, rejecting limits below the spec defaults.
    ///
    /// # Errors
    /// Returns [`WebGpuError::Limit`] when any limit is below default.
    pub fn new(limits: Limits, features: Features) -> Result<Self, WebGpuError> {
        limits.validate()?;
        Ok(Self { limits, features })
    }

    /// Adapter limits.
    #[must_use]
    pub const fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Adapter features.
    #[must_use]
    pub const fn features(&self) -> Features {
        self.features
    }

    /// Validates a device request per WebGPU §3.6.2 and creates the state.
    ///
    /// # Errors
    /// Returns [`WebGpuError::Limit`] for a limit above the adapter or
    /// [`WebGpuError::UnsupportedFeature`] for an unsupported feature.
    pub fn request_device(
        &self,
        required_limits: &Limits,
        required_features: Features,
    ) -> Result<DeviceState, WebGpuError> {
        required_limits.check_supported_by(&self.limits)?;
        required_features.check_supported_by(self.features)?;
        Ok(DeviceState {
            limits: required_limits.with_defaults(),
            features: required_features,
            scopes: Vec::new(),
            uncaptured: Vec::new(),
            lost: None,
        })
    }
}

/// Error scope filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorFilter {
    /// Validation errors.
    Validation,
    /// Out-of-memory errors.
    OutOfMemory,
    /// Internal errors.
    Internal,
}

/// One captured or uncaptured GPU error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuErrorInfo {
    /// Error class.
    pub filter: ErrorFilter,
    /// Human-readable diagnostic.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    filter: ErrorFilter,
    first: Option<GpuErrorInfo>,
}

/// Device state with limits, features, error scopes, and loss status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceState {
    limits: Limits,
    features: Features,
    scopes: Vec<Scope>,
    uncaptured: Vec<GpuErrorInfo>,
    lost: Option<String>,
}

impl DeviceState {
    /// Limits granted to the device.
    #[must_use]
    pub const fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Features granted to the device.
    #[must_use]
    pub const fn features(&self) -> Features {
        self.features
    }

    /// Whether the device has been lost.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.is_some()
    }

    /// Reason the device was lost, if any.
    #[must_use]
    pub fn lost_reason(&self) -> Option<&str> {
        self.lost.as_deref()
    }

    /// Marks the device lost with `reason` (WebGPU §3.4.2 device loss).
    pub fn lose(&mut self, reason: &str) {
        if self.lost.is_none() {
            self.lost = Some(reason.to_owned());
        }
    }

    /// Pushes an error scope filter onto the stack (WebGPU §3.4.3).
    pub fn push_error_scope(&mut self, filter: ErrorFilter) {
        self.scopes.push(Scope {
            filter,
            first: None,
        });
    }

    /// Pops the top error scope, which must match `filter`.
    ///
    /// # Errors
    /// Returns [`WebGpuError::State`] when the stack is empty or the top
    /// filter differs from `filter`.
    pub fn pop_error_scope(
        &mut self,
        filter: ErrorFilter,
    ) -> Result<Option<GpuErrorInfo>, WebGpuError> {
        let top = self
            .scopes
            .last()
            .ok_or(WebGpuError::State("error scope stack is empty"))?;
        if top.filter != filter {
            return Err(WebGpuError::State("error scope filter mismatch"));
        }
        let scope = self
            .scopes
            .pop()
            .ok_or(WebGpuError::State("error scope stack is empty"))?;
        Ok(scope.first)
    }

    /// Delivers an error to the topmost matching error scope, or records it
    /// as an uncaptured error. Returns true when a scope captured the error.
    pub fn report_error(&mut self, filter: ErrorFilter, message: &str) -> bool {
        let info = GpuErrorInfo {
            filter,
            message: message.to_owned(),
        };
        if let Some(scope) = self
            .scopes
            .iter_mut()
            .rev()
            .find(|scope| scope.filter == filter)
        {
            if scope.first.is_none() {
                scope.first = Some(info);
            }
            return true;
        }
        self.uncaptured.push(info);
        false
    }

    /// Errors not captured by any scope.
    #[must_use]
    pub fn uncaptured_errors(&self) -> &[GpuErrorInfo] {
        &self.uncaptured
    }
}

/// Validates a WebGPU buffer descriptor's size and usage bits.
///
/// Spec: W3C WebGPU §5.3 (`GPUBufferDescriptor`).
///
/// # Errors
/// Returns [`WebGpuError::Limit`] for size above `maxBufferSize` and
/// [`WebGpuError::Validation`] for empty or unknown usage bits.
pub fn validate_buffer_descriptor(
    size: u64,
    usage: BufferUsage,
    limits: &Limits,
) -> Result<(), WebGpuError> {
    if size > limits.max_buffer_size {
        return Err(WebGpuError::Limit("maxBufferSize"));
    }
    let bits = usage.bits();
    if bits == 0 || bits & !0x3f != 0 {
        return Err(WebGpuError::Validation("buffer usage"));
    }
    Ok(())
}

/// Validates `queue.writeBuffer` alignment and bounds.
///
/// Spec: W3C WebGPU §5.5 (`GPUBufferUsage.COPY_DST` writes via
/// `GPUQueue.writeBuffer` require 4-byte alignment and in-range bytes).
///
/// # Errors
/// Returns [`WebGpuError::Validation`] for unaligned or out-of-bounds writes.
pub fn validate_queue_write_buffer(
    offset: u64,
    data_len: usize,
    buffer_size: u64,
) -> Result<(), WebGpuError> {
    let length = u64::try_from(data_len).map_err(|_| WebGpuError::Validation("write size"))?;
    if !offset.is_multiple_of(4) || !length.is_multiple_of(4) {
        return Err(WebGpuError::Validation("write alignment"));
    }
    let end = offset
        .checked_add(length)
        .ok_or(WebGpuError::Validation("write bounds"))?;
    if end > buffer_size {
        return Err(WebGpuError::Validation("write bounds"));
    }
    Ok(())
}

/// Validates `copyBufferToBuffer` alignment, bounds, and overlap.
///
/// Spec: W3C WebGPU §19.1 (`GPUBuffer.copyBufferToBuffer` and
/// `GPUCommandEncoder.copyBufferToBuffer` validation).
///
/// # Errors
/// Returns [`WebGpuError::Validation`] for alignment, bounds, or same-buffer overlap.
pub fn validate_copy_buffer_to_buffer(
    source_offset: u64,
    destination_offset: u64,
    size: u64,
    source_size: u64,
    destination_size: u64,
    same_buffer: bool,
) -> Result<(), WebGpuError> {
    if !source_offset.is_multiple_of(4)
        || !destination_offset.is_multiple_of(4)
        || !size.is_multiple_of(4)
    {
        return Err(WebGpuError::Validation("copy alignment"));
    }
    let source_end = source_offset
        .checked_add(size)
        .ok_or(WebGpuError::Validation("copy bounds"))?;
    let destination_end = destination_offset
        .checked_add(size)
        .ok_or(WebGpuError::Validation("copy bounds"))?;
    if source_end > source_size || destination_end > destination_size {
        return Err(WebGpuError::Validation("copy bounds"));
    }
    if same_buffer && size > 0 && source_offset < destination_end && destination_offset < source_end
    {
        return Err(WebGpuError::Validation("copy overlap"));
    }
    Ok(())
}

/// Validates a compute dispatch against workgroup limits.
///
/// Spec: W3C WebGPU §15 (`GPUComputePassEncoder.dispatchWorkgroups` and
/// `maxComputeInvocationsPerWorkgroup` / per-dimension workgroup limits).
///
/// # Errors
/// Returns [`WebGpuError::Validation`] for a zero workgroup dimension and
/// [`WebGpuError::Limit`] when a workgroup or dispatch limit is exceeded.
pub fn validate_compute_dispatch(
    workgroups: Extent3d,
    workgroup_size: [u32; 3],
    limits: &Limits,
) -> Result<(), WebGpuError> {
    let [x, y, z] = workgroup_size;
    if x == 0 || y == 0 || z == 0 {
        return Err(WebGpuError::Validation("workgroup size"));
    }
    if u64::from(x) > limits.max_compute_workgroup_size_x {
        return Err(WebGpuError::Limit("maxComputeWorkgroupSizeX"));
    }
    if u64::from(y) > limits.max_compute_workgroup_size_y {
        return Err(WebGpuError::Limit("maxComputeWorkgroupSizeY"));
    }
    if u64::from(z) > limits.max_compute_workgroup_size_z {
        return Err(WebGpuError::Limit("maxComputeWorkgroupSizeZ"));
    }
    let invocations = u64::from(x)
        .checked_mul(u64::from(y))
        .and_then(|value| value.checked_mul(u64::from(z)))
        .ok_or(WebGpuError::Limit("maxComputeInvocationsPerWorkgroup"))?;
    if invocations > limits.max_compute_invocations_per_workgroup {
        return Err(WebGpuError::Limit("maxComputeInvocationsPerWorkgroup"));
    }
    let max_dimension = limits.max_compute_workgroups_per_dimension;
    if u64::from(workgroups.width) > max_dimension
        || u64::from(workgroups.height) > max_dimension
        || u64::from(workgroups.depth) > max_dimension
    {
        return Err(WebGpuError::Limit("maxComputeWorkgroupsPerDimension"));
    }
    Ok(())
}

/// Texture dimension class for extent validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureDimension {
    /// 1D texture.
    D1,
    /// 2D texture or array.
    D2,
    /// 3D texture.
    D3,
}

/// Validates a texture extent against the WebGPU dimension limits.
///
/// Spec: W3C WebGPU §3.6.2 and §6 (`GPUTextureDescriptor` size limits).
///
/// # Errors
/// Returns [`WebGpuError::Validation`] for zero or mismatched fixed
/// dimensions and [`WebGpuError::Limit`] for extents above the limit.
pub fn validate_texture_extent(
    dimension: TextureDimension,
    width: u32,
    height: u32,
    depth_or_layers: u32,
    limits: &Limits,
) -> Result<(), WebGpuError> {
    match dimension {
        TextureDimension::D1 => {
            if width == 0 || height != 1 || depth_or_layers != 1 {
                return Err(WebGpuError::Validation("1D texture extent"));
            }
            if u64::from(width) > limits.max_texture_dimension_1d {
                return Err(WebGpuError::Limit("maxTextureDimension1D"));
            }
        }
        TextureDimension::D2 => {
            if width == 0 || height == 0 || depth_or_layers == 0 {
                return Err(WebGpuError::Validation("2D texture extent"));
            }
            if u64::from(width) > limits.max_texture_dimension_2d
                || u64::from(height) > limits.max_texture_dimension_2d
            {
                return Err(WebGpuError::Limit("maxTextureDimension2D"));
            }
            if u64::from(depth_or_layers) > limits.max_texture_array_layers {
                return Err(WebGpuError::Limit("maxTextureArrayLayers"));
            }
        }
        TextureDimension::D3 => {
            if width == 0 || height == 0 || depth_or_layers == 0 {
                return Err(WebGpuError::Validation("3D texture extent"));
            }
            if u64::from(width) > limits.max_texture_dimension_3d
                || u64::from(height) > limits.max_texture_dimension_3d
                || u64::from(depth_or_layers) > limits.max_texture_dimension_3d
            {
                return Err(WebGpuError::Limit("maxTextureDimension3D"));
            }
        }
    }
    Ok(())
}

/// Parses and validates `source`, requiring compute entry point `entry_point`
/// and checking its `@workgroup_size` against `limits`.
///
/// # Errors
/// Returns [`WebGpuError::Shader`] when the module or entry point is invalid,
/// and [`WebGpuError::Limit`] when the workgroup exceeds `limits`.
pub fn validate_compute_entry(
    source: &str,
    entry_point: &str,
    limits: &Limits,
) -> Result<[u32; 3], WebGpuError> {
    let module = parse_wgsl(source).map_err(|error| WebGpuError::Shader(error.to_string()))?;
    let validated =
        validate_module(&module).map_err(|error| WebGpuError::Shader(error.to_string()))?;
    if validated.entry_points.get(entry_point) != Some(&ShaderStage::Compute) {
        return Err(WebGpuError::Shader(format!(
            "compute entry point {entry_point} is missing"
        )));
    }
    let function = module
        .functions
        .iter()
        .find(|function| function.name == entry_point)
        .ok_or_else(|| WebGpuError::Shader(format!("entry point {entry_point} not found")))?;
    let workgroup_size = function.workgroup_size.ok_or_else(|| {
        WebGpuError::Shader(format!("entry point {entry_point} has no workgroup size"))
    })?;
    validate_compute_dispatch(Extent3d::new(1, 1, 1), workgroup_size, limits)?;
    Ok(workgroup_size)
}

/// Parses and validates `source`, requiring a compute entry point named `cs_main`.
///
/// # Errors
/// Returns [`WebGpuError::Shader`] when parsing or validation fails and
/// [`WebGpuError::Limit`] when the workgroup exceeds default WebGPU limits.
pub fn validate_compute_wgsl(source: &str) -> Result<(), WebGpuError> {
    validate_compute_entry(source, "cs_main", &Limits::DEFAULT).map(|_| ())
}

/// Validates the built-in increment shader and dispatches it when Metal is available.
///
/// Each input word is incremented by one. On targets where `ae-gpu` reports that
/// the backend or device is unavailable, the shader is left validated and no
/// dispatch is attempted.
///
/// # Errors
/// Returns [`WebGpuError`] when the shader is invalid, the input length is out of
/// range, or a created device fails the dispatch.
pub fn dispatch_increment(input: &[u32]) -> Result<ComputeOutcome, WebGpuError> {
    validate_compute_wgsl(SHADER)?;
    if input.is_empty() || input.len() > 256 {
        return Err(WebGpuError::Input);
    }
    let device = match Device::new(BackendKind::Metal) {
        Ok(device) => device,
        Err(GpuError::BackendUnavailable(_)) => {
            return Ok(ComputeOutcome::ValidatedOnly(
                "Metal HAL is not available on this target",
            ));
        }
        Err(GpuError::DeviceCreation(_)) => {
            return Ok(ComputeOutcome::ValidatedOnly(
                "Metal device could not be created",
            ));
        }
        Err(error) => return Err(WebGpuError::Gpu(error.to_string())),
    };
    dispatch_on(&device, input).map(ComputeOutcome::Dispatched)
}

fn dispatch_on(device: &Device, input: &[u32]) -> Result<Vec<u32>, WebGpuError> {
    let library = device
        .compile_wgsl(SHADER)
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
    let pipeline = device
        .create_compute_pipeline(&library, "cs_main")
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
    let mut bytes = Vec::with_capacity(input.len().saturating_mul(4));
    for word in input {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    let input_buffer = device
        .create_buffer_with_data(
            &bytes,
            BufferUsage::STORAGE_READ.union(BufferUsage::COPY_DST),
        )
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
    let output_buffer = device
        .create_buffer(
            bytes.len(),
            BufferUsage::STORAGE_WRITE.union(BufferUsage::COPY_SRC),
        )
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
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
    let threads = u32::try_from(input.len()).map_err(|_| WebGpuError::Input)?;
    device
        .execute_compute(ComputeDispatch {
            pipeline: &pipeline,
            bindings: &bindings,
            threads: Extent3d::new(threads, 1, 1),
            threads_per_workgroup: Extent3d::new(1, 1, 1),
        })
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
    let read = device
        .read_buffer(&output_buffer, 0, bytes.len())
        .map_err(|error| WebGpuError::Gpu(error.to_string()))?;
    let (chunks, rest) = read.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(WebGpuError::Gpu(
            "readback length is not a multiple of 4".to_owned(),
        ));
    }
    Ok(chunks
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE_WORKGROUP_SHADER: &str = r"
@compute @workgroup_size(512, 1, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let _ = gid;
}
";

    #[test]
    fn rejects_a_shader_without_compute_entry() {
        assert!(matches!(
            validate_compute_wgsl("fn helper() {}"),
            Err(WebGpuError::Shader(_))
        ));
    }

    #[test]
    fn workgroup_size_must_fit_default_and_custom_limits() -> Result<(), WebGpuError> {
        assert_eq!(
            validate_compute_wgsl(WIDE_WORKGROUP_SHADER),
            Err(WebGpuError::Limit("maxComputeWorkgroupSizeX"))
        );
        let mut limits = Limits::DEFAULT;
        limits.max_compute_workgroup_size_x = 512;
        limits.max_compute_invocations_per_workgroup = 512;
        assert_eq!(
            validate_compute_entry(WIDE_WORKGROUP_SHADER, "cs_main", &limits)?,
            [512, 1, 1]
        );
        assert_eq!(
            validate_compute_entry(SHADER, "cs_main", &Limits::DEFAULT)?,
            [1, 1, 1]
        );
        assert!(matches!(
            validate_compute_entry(SHADER, "other", &Limits::DEFAULT),
            Err(WebGpuError::Shader(_))
        ));
        Ok(())
    }

    #[test]
    fn validates_and_dispatches_when_the_hal_can() -> Result<(), WebGpuError> {
        match dispatch_increment(&[3, 5, 8, 13])? {
            ComputeOutcome::Dispatched(values) => assert_eq!(values, vec![4, 6, 9, 14]),
            ComputeOutcome::ValidatedOnly(reason) => {
                if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    return Err(WebGpuError::Gpu(reason.to_owned()));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn limits_defaults_match_the_spec_table_and_validate() -> Result<(), WebGpuError> {
        let limits = Limits::DEFAULT;
        assert_eq!(limits.max_texture_dimension_2d, 8192);
        assert_eq!(limits.max_buffer_size, 268_435_456);
        assert_eq!(limits.max_compute_invocations_per_workgroup, 256);
        assert_eq!(limits.max_compute_workgroup_size_z, 64);
        assert_eq!(limits.max_compute_workgroups_per_dimension, 65_535);
        limits.validate()?;

        let mut low = limits.clone();
        low.max_bind_groups = 2;
        assert_eq!(low.validate(), Err(WebGpuError::Limit("maxBindGroups")));
        let mut unaligned = limits.clone();
        unaligned.min_uniform_buffer_offset_alignment = 384;
        assert_eq!(
            unaligned.validate(),
            Err(WebGpuError::Limit("bufferOffsetAlignment"))
        );

        let mut adapter_limits = limits.clone();
        adapter_limits.max_buffer_size = 512 * 1024 * 1024;
        let mut required = limits.clone();
        required.max_buffer_size = 400 * 1024 * 1024;
        assert_eq!(required.check_supported_by(&adapter_limits), Ok(()));
        required.max_buffer_size = 600 * 1024 * 1024;
        assert_eq!(
            required.check_supported_by(&adapter_limits),
            Err(WebGpuError::Limit("maxBufferSize"))
        );
        Ok(())
    }

    #[test]
    fn adapter_request_checks_features_and_limits() -> Result<(), WebGpuError> {
        let mut adapter_limits = Limits::DEFAULT;
        adapter_limits.max_compute_workgroup_size_x = 512;
        let features = Features::TIMESTAMP_QUERY.union(Features::SUBGROUPS);
        let adapter = Adapter::new(adapter_limits, features)?;
        let mut required = Limits::DEFAULT;
        required.max_compute_workgroup_size_x = 512;
        let device = adapter.request_device(&required, Features::TIMESTAMP_QUERY)?;
        assert_eq!(device.limits().max_compute_workgroup_size_x, 512);
        assert!(device.features().contains(Features::TIMESTAMP_QUERY));
        assert!(!device.is_lost());

        let mut too_high = Limits::DEFAULT;
        too_high.max_texture_dimension_2d = 16_384;
        assert_eq!(
            adapter.request_device(&too_high, Features::EMPTY),
            Err(WebGpuError::Limit("maxTextureDimension2D"))
        );
        assert_eq!(
            adapter.request_device(&Limits::DEFAULT, Features::FLOAT32_BLENDABLE),
            Err(WebGpuError::UnsupportedFeature(
                "requested feature is not in adapter.features"
            ))
        );

        let lower = Limits {
            max_bind_groups: 1,
            ..Limits::DEFAULT
        };
        let device = adapter.request_device(&lower, Features::EMPTY)?;
        assert_eq!(device.limits().max_bind_groups, 4);
        Ok(())
    }

    #[test]
    fn error_scopes_capture_nested_and_uncaptured_errors() -> Result<(), WebGpuError> {
        let adapter = Adapter::new(Limits::DEFAULT, Features::EMPTY)?;
        let mut device = adapter.request_device(&Limits::DEFAULT, Features::EMPTY)?;
        assert_eq!(
            device.pop_error_scope(ErrorFilter::Validation),
            Err(WebGpuError::State("error scope stack is empty"))
        );
        device.push_error_scope(ErrorFilter::Validation);
        device.push_error_scope(ErrorFilter::OutOfMemory);
        assert!(device.report_error(ErrorFilter::Validation, "bad binding"));
        assert!(!device.report_error(ErrorFilter::Internal, "driver bug"));
        assert_eq!(device.uncaptured_errors().len(), 1);
        assert_eq!(
            device.pop_error_scope(ErrorFilter::Validation),
            Err(WebGpuError::State("error scope filter mismatch"))
        );
        let oom = device.pop_error_scope(ErrorFilter::OutOfMemory)?;
        assert!(oom.is_none());
        let validation = device.pop_error_scope(ErrorFilter::Validation)?;
        let info = validation.ok_or(WebGpuError::State("missing scope error"))?;
        assert_eq!(info.filter, ErrorFilter::Validation);
        assert_eq!(info.message, "bad binding");

        device.lose("GPU reset");
        assert!(device.is_lost());
        assert_eq!(device.lost_reason(), Some("GPU reset"));
        Ok(())
    }

    #[test]
    fn buffer_and_copy_validation() -> Result<(), WebGpuError> {
        let limits = Limits::DEFAULT;
        validate_buffer_descriptor(
            16,
            BufferUsage::STORAGE_READ.union(BufferUsage::COPY_DST),
            &limits,
        )?;
        assert_eq!(
            validate_buffer_descriptor(limits.max_buffer_size + 1, BufferUsage::COPY_DST, &limits),
            Err(WebGpuError::Limit("maxBufferSize"))
        );
        assert_eq!(
            validate_buffer_descriptor(16, BufferUsage::STORAGE_READ, &limits),
            Ok(())
        );
        validate_queue_write_buffer(0, 16, 64)?;
        assert_eq!(
            validate_queue_write_buffer(2, 16, 64),
            Err(WebGpuError::Validation("write alignment"))
        );
        assert_eq!(
            validate_queue_write_buffer(0, 6, 64),
            Err(WebGpuError::Validation("write alignment"))
        );
        assert_eq!(
            validate_queue_write_buffer(60, 8, 64),
            Err(WebGpuError::Validation("write bounds"))
        );
        validate_copy_buffer_to_buffer(0, 16, 16, 64, 64, true)?;
        assert_eq!(
            validate_copy_buffer_to_buffer(0, 8, 16, 64, 64, true),
            Err(WebGpuError::Validation("copy overlap"))
        );
        assert_eq!(
            validate_copy_buffer_to_buffer(0, 8, 16, 64, 64, false),
            Ok(())
        );
        assert_eq!(
            validate_copy_buffer_to_buffer(0, 0, 8, 4, 64, false),
            Err(WebGpuError::Validation("copy bounds"))
        );
        Ok(())
    }

    #[test]
    fn compute_dispatch_and_texture_extent_validation() -> Result<(), WebGpuError> {
        let limits = Limits::DEFAULT;
        validate_compute_dispatch(Extent3d::new(65_535, 1, 1), [16, 16, 1], &limits)?;
        assert_eq!(
            validate_compute_dispatch(Extent3d::new(1, 1, 1), [16, 17, 1], &limits),
            Err(WebGpuError::Limit("maxComputeInvocationsPerWorkgroup"))
        );
        assert_eq!(
            validate_compute_dispatch(Extent3d::new(1, 1, 1), [0, 1, 1], &limits),
            Err(WebGpuError::Validation("workgroup size"))
        );
        assert_eq!(
            validate_compute_dispatch(Extent3d::new(65_536, 1, 1), [1, 1, 1], &limits),
            Err(WebGpuError::Limit("maxComputeWorkgroupsPerDimension"))
        );

        validate_texture_extent(TextureDimension::D1, 8_192, 1, 1, &limits)?;
        assert_eq!(
            validate_texture_extent(TextureDimension::D1, 8_192, 2, 1, &limits),
            Err(WebGpuError::Validation("1D texture extent"))
        );
        validate_texture_extent(TextureDimension::D2, 8_192, 8_192, 256, &limits)?;
        assert_eq!(
            validate_texture_extent(TextureDimension::D2, 8_193, 1, 1, &limits),
            Err(WebGpuError::Limit("maxTextureDimension2D"))
        );
        validate_texture_extent(TextureDimension::D3, 2_048, 2_048, 2_048, &limits)?;
        assert_eq!(
            validate_texture_extent(TextureDimension::D3, 0, 1, 1, &limits),
            Err(WebGpuError::Validation("3D texture extent"))
        );
        Ok(())
    }
}
