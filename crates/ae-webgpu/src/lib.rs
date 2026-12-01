#![forbid(unsafe_code)]

//! Compute WGSL validation through `ae-shader`, with one optional dispatch.
//!
//! When `ae-gpu`'s existing safe HAL can create a Metal device, [`dispatch_increment`]
//! runs a single compute pass. Otherwise the shader is only validated. This crate
//! is not a W3C WebGPU implementation and does not claim `MotionMark`, WPT, or a
//! hardware video overlay.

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
#[derive(Debug)]
pub enum WebGpuError {
    /// `ae-shader` rejected the module.
    Shader(String),
    /// The input slice was empty or longer than 256 words.
    Input,
    /// The HAL accepted the device but rejected the dispatch.
    Gpu(String),
}

impl fmt::Display for WebGpuError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shader(message) => write!(formatter, "WGSL validation failed: {message}"),
            Self::Input => formatter.write_str("compute input length is out of range"),
            Self::Gpu(message) => write!(formatter, "GPU dispatch failed: {message}"),
        }
    }
}

impl std::error::Error for WebGpuError {}

/// Parses and validates `source`, requiring a compute entry point named `cs_main`.
///
/// # Errors
/// Returns [`WebGpuError::Shader`] when parsing or validation fails.
pub fn validate_compute_wgsl(source: &str) -> Result<(), WebGpuError> {
    let module = parse_wgsl(source).map_err(|error| WebGpuError::Shader(error.to_string()))?;
    let validated =
        validate_module(&module).map_err(|error| WebGpuError::Shader(error.to_string()))?;
    if validated.entry_points.get("cs_main") != Some(&ShaderStage::Compute) {
        return Err(WebGpuError::Shader(
            "compute entry point cs_main is missing".to_owned(),
        ));
    }
    Ok(())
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

    #[test]
    fn rejects_a_shader_without_compute_entry() {
        assert!(validate_compute_wgsl("fn helper() {}").is_err());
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
}
