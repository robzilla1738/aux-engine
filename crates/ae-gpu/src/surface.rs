//! Exportable shared GPU surfaces, timeline fences, and 3-to-4-buffer swapchains (`HOST-09a`).
//!
//! Portable descriptors and swapchain validation live here in safe Rust. Native
//! macOS `IOSurface` + `MTLSharedEvent` backing lives inside `metal/` (Tier 1);
//! Linux `dmabuf` and Windows `D3D12` return explicit [`GpuError::BackendUnavailable`]
//! until their hardware backends are wired — never silent CPU fallback copies.
//!
//! Spec: Aux Engine SPEC §7.3 (Surface contract 3) & §13 (Direct bare-metal GPU HAL).

use crate::{Extent3d, GpuError, PixelFormat, TextureUsage};

/// Minimum swapchain buffers per view (`HOST-09a`).
pub const MIN_SWAPCHAIN_BUFFERS: u8 = 3;
/// Maximum swapchain buffers per view (`HOST-09a`).
pub const MAX_SWAPCHAIN_BUFFERS: u8 = 4;

/// Native exportable backing mechanism for a [`SharedSurface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedSurfaceKind {
    /// macOS `IOSurface` shared across processes and `MTLTexture`.
    IoSurface,
    /// Linux `dmabuf` buffer backed by Vulkan external memory fd.
    DmaBuf,
    /// Windows Direct3D 12 NT shared texture handle.
    D3d12Shared,
}

/// Platform handle identifying an exported shared GPU surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportedSurfaceHandle {
    /// macOS `IOSurfaceID` (non-zero).
    IoSurfaceId(u32),
    /// Linux `dmabuf` file descriptor (borrowed; caller owns lifetime via IPC `OwnedFd`).
    DmaBufFd(i32),
    /// Windows D3D12 NT shared handle paired with adapter LUID.
    D3d12Shared {
        /// Opaque NT handle value.
        handle: u64,
        /// Adapter `LUID` bytes.
        luid: [u8; 8],
    },
}

impl ExportedSurfaceHandle {
    /// Backing kind corresponding to this handle.
    #[must_use]
    pub const fn kind(self) -> SharedSurfaceKind {
        match self {
            Self::IoSurfaceId(_) => SharedSurfaceKind::IoSurface,
            Self::DmaBufFd(_) => SharedSurfaceKind::DmaBuf,
            Self::D3d12Shared { .. } => SharedSurfaceKind::D3d12Shared,
        }
    }
}

/// Validated geometry and format descriptor for an exportable shared surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedSurfaceDesc {
    /// Surface width in device pixels.
    pub width: u32,
    /// Surface height in device pixels.
    pub height: u32,
    /// Pixel format.
    pub format: PixelFormat,
    /// Row stride in bytes (aligned up by hardware if zero on creation).
    pub bytes_per_row: usize,
    /// Permitted GPU usage flags.
    pub usage: TextureUsage,
}

impl SharedSurfaceDesc {
    /// Builds a render-target + shader-read shared surface descriptor.
    #[must_use]
    pub const fn render_target(width: u32, height: u32, format: PixelFormat) -> Self {
        let bpp = format.bytes_per_pixel();
        let bytes_per_row = (width as usize).saturating_mul(bpp);
        Self {
            width,
            height,
            format,
            bytes_per_row,
            usage: TextureUsage::RENDER_TARGET.union(TextureUsage::SHADER_READ),
        }
    }

    /// Validates dimensions, stride, and overflow bounds.
    ///
    /// # Errors
    /// Returns [`GpuError::Validation`] if dimensions are zero, stride is smaller
    /// than a tightly packed row, or total allocation size overflows `usize`.
    pub fn validate(&self) -> Result<usize, GpuError> {
        let size = Extent3d::new(self.width, self.height, 1);
        let packed_total = crate::checked_texture_size(size, self.format)?;
        let min_stride = usize::try_from(self.width)
            .ok()
            .and_then(|w| w.checked_mul(self.format.bytes_per_pixel()))
            .ok_or_else(|| crate::validation("shared surface row stride overflows usize"))?;
        if self.bytes_per_row < min_stride {
            return Err(crate::validation(format!(
                "shared surface stride {} is smaller than minimum {min_stride}",
                self.bytes_per_row
            )));
        }
        let alloc = self
            .bytes_per_row
            .checked_mul(
                usize::try_from(self.height)
                    .map_err(|_| crate::validation("shared surface height overflows usize"))?,
            )
            .ok_or_else(|| crate::validation("shared surface byte size overflows usize"))?;
        debug_assert!(alloc >= packed_total);
        Ok(alloc)
    }
}

/// Swapchain buffer configuration enforcing 3 to 4 buffers per view (`HOST-09a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainConfig {
    /// Ring depth (`3..=4`).
    pub buffer_count: u8,
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
    /// Pixel format.
    pub format: PixelFormat,
}

impl SwapchainConfig {
    /// Builds a validated 3-to-4-buffer swapchain configuration.
    ///
    /// # Errors
    /// Returns [`GpuError::Validation`] if `buffer_count` is outside `3..=4` or
    /// surface dimensions overflow/are zero.
    pub fn new(
        buffer_count: u8,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<Self, GpuError> {
        let cfg = Self {
            buffer_count,
            width,
            height,
            format,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates ring depth and surface dimensions.
    ///
    /// # Errors
    /// Returns [`GpuError::Validation`] when invariants fail.
    pub fn validate(&self) -> Result<(), GpuError> {
        if !(MIN_SWAPCHAIN_BUFFERS..=MAX_SWAPCHAIN_BUFFERS).contains(&self.buffer_count) {
            return Err(crate::validation(format!(
                "swapchain buffer count {} must be in {MIN_SWAPCHAIN_BUFFERS}..={MAX_SWAPCHAIN_BUFFERS}",
                self.buffer_count
            )));
        }
        let _ =
            SharedSurfaceDesc::render_target(self.width, self.height, self.format).validate()?;
        Ok(())
    }
}

/// Monotonic timeline fence signal/wait point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FencePoint {
    /// Non-zero fence resource ID.
    pub fence_id: u64,
    /// Monotonic counter value.
    pub value: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapchain_config_enforces_three_to_four_buffers_and_valid_dims() {
        assert!(SwapchainConfig::new(2, 64, 64, PixelFormat::Bgra8Unorm).is_err());
        assert!(SwapchainConfig::new(5, 64, 64, PixelFormat::Bgra8Unorm).is_err());
        assert!(SwapchainConfig::new(3, 0, 64, PixelFormat::Bgra8Unorm).is_err());
        assert!(SwapchainConfig::new(3, 64, 64, PixelFormat::Bgra8Unorm).is_ok());
        assert!(SwapchainConfig::new(4, 128, 72, PixelFormat::Rgba8Unorm).is_ok());
        assert_eq!(
            ExportedSurfaceHandle::IoSurfaceId(7).kind(),
            SharedSurfaceKind::IoSurface
        );
    }

    #[test]
    fn shared_surface_desc_rejects_short_stride_and_overflow() {
        let mut desc = SharedSurfaceDesc::render_target(16, 16, PixelFormat::Bgra8Unorm);
        assert_eq!(desc.validate().ok(), Some(16 * 16 * 4));
        desc.bytes_per_row = 32;
        assert!(desc.validate().is_err());
    }
}
