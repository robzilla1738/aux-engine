//! One offscreen frame through the existing `ae-gpu` Metal render path.
//!
//! Spec: Aux Engine SPEC §13 (bare-metal GPU HAL). This submits a render pass
//! and reads the texture back. It does not present a `CALayer`, and it does
//! not measure dropped frames.

use ae_gpu::{
    BackendKind, Device, DrawCommand, Extent3d, PixelFormat, PrimitiveTopology, RenderEntryPoints,
    RenderPassDesc, TextureUsage,
};

use crate::error::{CompositorError, validation};

const MAX_FRAME_EDGE: u32 = 256;

/// Solid color drawn by the frame shader: `vec4(1, 0, 0.25, 1)` quantized to
/// 8-bit unorm the same way the `ae-gpu` render-pass test observes it.
pub const FRAME_CENTER_RGBA: [u8; 4] = [255, 0, 64, 255];

/// Pixels from one submitted offscreen frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed `Rgba8Unorm` bytes, row-major.
    pub pixels: Vec<u8>,
    /// Backend that executed the pass. This path is Metal only.
    pub backend: &'static str,
}

/// Submits one fullscreen triangle and reads the color target back.
///
/// The shader is the same coverage triangle the `ae-gpu` Metal render test
/// executes. `width` and `height` must be `1..=256`. There is no CPU stand-in:
/// if Metal is unavailable, this returns [`CompositorError::Metal`].
///
/// # Errors
/// Returns [`CompositorError::Validation`] for an empty or oversized frame and
/// [`CompositorError::Metal`] when device, shader, or readback fails.
pub fn present_one_frame(width: u32, height: u32) -> Result<PresentedFrame, CompositorError> {
    if !(1..=MAX_FRAME_EDGE).contains(&width) || !(1..=MAX_FRAME_EDGE).contains(&height) {
        return Err(validation(format!(
            "frame edges must be 1..={MAX_FRAME_EDGE}"
        )));
    }
    let device = Device::new(BackendKind::Metal)?;
    let library = device.compile_wgsl(FRAME_WGSL)?;
    let pipeline = device.create_render_pipeline(
        &library,
        RenderEntryPoints {
            vertex: "vs_main",
            fragment: "fs_main",
        },
        PixelFormat::Rgba8Unorm,
    )?;
    let usage = TextureUsage::RENDER_TARGET.union(TextureUsage::COPY_SRC);
    let target = device.create_texture(
        Extent3d::new(width, height, 1),
        PixelFormat::Rgba8Unorm,
        usage,
    )?;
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
    let width_px = usize::try_from(width).map_err(|_| validation("frame width"))?;
    let height_px = usize::try_from(height).map_err(|_| validation("frame height"))?;
    let expected = width_px
        .checked_mul(height_px)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| validation("frame byte length overflow"))?;
    if pixels.len() != expected {
        return Err(CompositorError::Metal(format!(
            "readback length {} does not match {expected}",
            pixels.len()
        )));
    }
    Ok(PresentedFrame {
        width,
        height,
        pixels,
        backend: "metal",
    })
}

/// Byte offset of pixel `(x, y)` in a packed frame.
#[must_use]
pub fn pixel_offset(frame: &PresentedFrame, x: u32, y: u32) -> Option<usize> {
    if x >= frame.width || y >= frame.height {
        return None;
    }
    let row = usize::try_from(y).ok()?;
    let stride = usize::try_from(frame.width).ok()?;
    let column = usize::try_from(x).ok()?;
    row.checked_mul(stride)?
        .checked_mul(4)?
        .checked_add(column.checked_mul(4)?)
}

const FRAME_WGSL: &str = r"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_an_empty_frame() {
        assert!(present_one_frame(0, 8).is_err());
        assert!(present_one_frame(8, 0).is_err());
        assert!(present_one_frame(257, 8).is_err());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn metal_offscreen_frame_matches_the_gpu_hal_triangle() -> Result<(), CompositorError> {
        let frame = present_one_frame(8, 8)?;
        assert_eq!(frame.backend, "metal");
        assert_eq!(frame.pixels.len(), 8 * 8 * 4);
        let offset = pixel_offset(&frame, 4, 4).ok_or_else(|| validation("center pixel"))?;
        let pixel = frame
            .pixels
            .get(offset..offset + 4)
            .ok_or_else(|| validation("center pixel bytes"))?;
        assert_eq!(pixel, &FRAME_CENTER_RGBA);
        Ok(())
    }
}
