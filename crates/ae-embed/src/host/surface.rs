//! Surface binding state machine.
//!
//! A view only paints into a surface the host bound and keeps alive. Binding,
//! resizing, suspending, reattaching, and detaching each move an explicit state
//! machine and (except suspend) mint a new [`SurfaceGeneration`], so a frame
//! produced for an old geometry can never be presented against a new one.
//!
//! Nothing here allocates a native object. [`SurfaceDescriptor`] is pure data:
//! the layer/window/surface number is the host's, and the engine never
//! dereferences it.
//!
//! Spec: Aux Engine SPEC §21 (`HostSurface`); Moonshot 03 contract row
//! "Surface binding" (bind/resize/suspend/reattach/detach carrying device scale,
//! viewport in points, pixel extent, colour space, visibility, and generation).

use super::error::SurfaceReject;
use super::ids::SurfaceGeneration;

/// Viewport size in logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportPoints {
    /// Width in points.
    pub width: f64,
    /// Height in points.
    pub height: f64,
}

impl ViewportPoints {
    /// Builds a point extent.
    #[must_use]
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }

    /// Whether both axes are finite and positive.
    #[must_use]
    pub fn is_positive(&self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }

    /// Pixel extent this viewport maps to at `scale`, widened to the next whole
    /// device pixel.
    #[must_use]
    pub fn to_pixels(&self, scale: f64) -> (u32, u32) {
        (
            ceil_pixels(self.width * scale),
            ceil_pixels(self.height * scale),
        )
    }
}

/// Width in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelExtent {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl PixelExtent {
    /// Builds a pixel extent.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Bytes one tightly packed row needs at `bytes_per_pixel`.
    #[must_use]
    pub const fn packed_stride(&self, bytes_per_pixel: usize) -> usize {
        self.width as usize * bytes_per_pixel
    }
}

fn ceil_pixels(value: f64) -> u32 {
    let rounded = value.ceil();
    if !rounded.is_finite() || rounded <= 0.0 {
        return 0;
    }
    // `u32::MAX` is a hard ceiling: no compositor surface is that large.
    if rounded >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    // Truncation is lossless after `ceil` and the range test above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        rounded as u32
    }
}

/// Colour space a surface is bound with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColourSpace {
    /// Standard sRGB, 8-bit.
    Srgb,
    /// Display P3, 8-bit.
    DisplayP3,
    /// Linear-light sRGB, 16-bit float.
    LinearSrgb,
}

impl ColourSpace {
    /// Zero-copy label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display-p3",
            Self::LinearSrgb => "srgb-linear",
        }
    }
}

/// Minimum swapchain buffers per view under surface contract 3.
pub const MIN_SWAPCHAIN_BUFFERS: u8 = 3;
/// Maximum swapchain buffers per view under surface contract 3.
pub const MAX_SWAPCHAIN_BUFFERS: u8 = 4;

/// Pure-data descriptor identifying a surface's cross-process backing handle.
///
/// The engine never dereferences OS handles inside `ae-embed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceBacking {
    /// CPU-accessible byte slice supplied by the caller.
    CpuMemory,
    /// macOS `IOSurfaceID` shared with the GPU process.
    IoSurface {
        /// Non-zero `IOSurfaceID`.
        id: u32,
    },
    /// Linux `dmabuf` metadata referencing a descriptor owned by the IPC layer.
    DmaBuf {
        /// Borrowed descriptor number for validation/tracing only.
        fd: i32,
        /// DRM format modifier.
        modifier: u64,
        /// Plane byte offset.
        offset: u32,
    },
    /// Windows Direct3D 12 NT shared texture handle metadata.
    D3d12Shared {
        /// Opaque handle value.
        handle: u64,
        /// Adapter `LUID` bytes.
        luid: [u8; 8],
    },
}

impl SurfaceBacking {
    /// Returns whether this backing represents a zero-copy GPU/shared texture handle.
    #[must_use]
    pub const fn is_zero_copy_gpu(self) -> bool {
        !matches!(self, Self::CpuMemory)
    }
}

/// Monotonic timeline fence pair passed with contract-3 frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FenceToken {
    /// Non-zero fence resource identifier.
    pub id: u64,
    /// Monotonic counter value.
    pub value: u64,
}

/// Swapchain buffer ring configuration per view (`3..=4` buffers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainSpec {
    /// Ring depth (`3..=4`).
    pub buffer_count: u8,
}

impl SwapchainSpec {
    /// Builds a validated `3..=4`-buffer swapchain spec.
    ///
    /// # Errors
    /// [`SurfaceReject::InvalidSwapchainCount`] when outside `3..=4`.
    pub const fn new(buffer_count: u8) -> Result<Self, SurfaceReject> {
        if buffer_count < MIN_SWAPCHAIN_BUFFERS || buffer_count > MAX_SWAPCHAIN_BUFFERS {
            return Err(SurfaceReject::InvalidSwapchainCount {
                supplied: buffer_count,
            });
        }
        Ok(Self { buffer_count })
    }
}

impl Default for SwapchainSpec {
    fn default() -> Self {
        Self {
            buffer_count: MIN_SWAPCHAIN_BUFFERS,
        }
    }
}

/// Everything the engine needs to validate frames for one binding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceDescriptor {
    /// Device scale (`2.0` on Retina, `1.5` at fractional zoom, …).
    pub device_scale: f64,
    /// Viewport in points.
    pub viewport: ViewportPoints,
    /// Backing store size in device pixels, `viewport × device_scale` rounded up.
    pub pixel_extent: PixelExtent,
    /// Surface colour space.
    pub colour_space: ColourSpace,
    /// Whether any part of the surface is on screen and receiving input.
    pub visible: bool,
    /// Cross-process surface backing descriptor (contract 3).
    pub backing: SurfaceBacking,
    /// Swapchain buffer ring depth (`3..=4`, contract 3).
    pub swapchain: SwapchainSpec,
}

impl SurfaceDescriptor {
    /// Builds a descriptor with default CPU memory backing and 3 swapchain buffers.
    #[must_use]
    pub const fn new(
        device_scale: f64,
        viewport: ViewportPoints,
        pixel_extent: PixelExtent,
        colour_space: ColourSpace,
        visible: bool,
    ) -> Self {
        Self {
            device_scale,
            viewport,
            pixel_extent,
            colour_space,
            visible,
            backing: SurfaceBacking::CpuMemory,
            swapchain: SwapchainSpec {
                buffer_count: MIN_SWAPCHAIN_BUFFERS,
            },
        }
    }

    /// Sets the cross-process GPU backing handle descriptor (contract 3).
    #[must_use]
    pub const fn with_backing(mut self, backing: SurfaceBacking) -> Self {
        self.backing = backing;
        self
    }

    /// Sets the swapchain ring depth (`3..=4`, contract 3).
    #[must_use]
    pub const fn with_swapchain(mut self, swapchain: SwapchainSpec) -> Self {
        self.swapchain = swapchain;
        self
    }

    /// Validates scale, extent, and the scale/extent agreement.
    ///
    /// # Errors
    /// [`SurfaceReject::BadScale`] for a non-finite or non-positive scale,
    /// [`SurfaceReject::EmptyExtent`] for a zero axis, and
    /// [`SurfaceReject::ScaleMismatch`] when the extent is not the rounded
    /// product of viewport and scale (one pixel of slack absorbs host rounding).
    pub fn validate(&self) -> Result<(), SurfaceReject> {
        if !self.device_scale.is_finite() || self.device_scale <= 0.0 {
            return Err(SurfaceReject::BadScale);
        }
        if !self.viewport.is_positive()
            || self.pixel_extent.width == 0
            || self.pixel_extent.height == 0
        {
            return Err(SurfaceReject::EmptyExtent);
        }
        let (want_w, want_h) = self.viewport.to_pixels(self.device_scale);
        let dw = want_w.abs_diff(self.pixel_extent.width);
        let dh = want_h.abs_diff(self.pixel_extent.height);
        if dw > 1 || dh > 1 {
            return Err(SurfaceReject::ScaleMismatch {
                expected: (want_w, want_h),
                supplied: (self.pixel_extent.width, self.pixel_extent.height),
            });
        }
        if self.swapchain.buffer_count < MIN_SWAPCHAIN_BUFFERS
            || self.swapchain.buffer_count > MAX_SWAPCHAIN_BUFFERS
        {
            return Err(SurfaceReject::InvalidSwapchainCount {
                supplied: self.swapchain.buffer_count,
            });
        }
        Ok(())
    }
}

/// Where a surface binding is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceState {
    /// No surface has ever been bound.
    Unbound,
    /// Bound and receiving frames.
    Active,
    /// Still bound, but asleep: frames are rejected until reattach.
    Suspended,
    /// Host dropped the native surface; pending frames are retired.
    Detached,
    /// The view is destroyed; nothing is accepted.
    Revoked,
}

impl SurfaceState {
    /// Label for diagnostics and error payloads.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unbound => "unbound",
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Detached => "detached",
            Self::Revoked => "revoked",
        }
    }

    /// Whether frames may be submitted now.
    #[must_use]
    pub const fn accepts_frames(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// One successful binding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceBinding {
    generation: SurfaceGeneration,
    descriptor: SurfaceDescriptor,
}

impl SurfaceBinding {
    /// Generation this binding minted.
    #[must_use]
    pub const fn generation(&self) -> SurfaceGeneration {
        self.generation
    }

    /// Descriptor the surface was bound with.
    #[must_use]
    pub const fn descriptor(&self) -> &SurfaceDescriptor {
        &self.descriptor
    }
}

/// Per-view surface state machine.
#[derive(Debug, Clone)]
pub struct SurfaceTable {
    state: SurfaceState,
    binding: Option<SurfaceBinding>,
    generation: SurfaceGeneration,
}

impl SurfaceTable {
    /// A table that has never been bound.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SurfaceState::Unbound,
            binding: None,
            generation: SurfaceGeneration::new(0),
        }
    }

    /// Current state.
    #[must_use]
    pub const fn state(&self) -> SurfaceState {
        self.state
    }

    /// Live binding, or `None` when suspended, detached, unbound, or revoked.
    ///
    /// A suspended surface keeps its descriptor; the caller can read it through
    /// [`Self::descriptor`] and resume with [`Self::reattach`].
    #[must_use]
    pub fn active(&self) -> Option<&SurfaceBinding> {
        if self.state == SurfaceState::Active {
            self.binding.as_ref()
        } else {
            None
        }
    }

    /// Descriptor of the last binding regardless of state.
    #[must_use]
    pub fn descriptor(&self) -> Option<&SurfaceDescriptor> {
        self.binding.as_ref().map(SurfaceBinding::descriptor)
    }

    /// Current (or most recent) surface generation. Zero before any bind.
    #[must_use]
    pub const fn generation(&self) -> SurfaceGeneration {
        self.generation
    }

    fn ensure_live(&self) -> Result<(), SurfaceReject> {
        if self.state == SurfaceState::Revoked {
            return Err(SurfaceReject::Revoked);
        }
        Ok(())
    }

    fn mint(&mut self, descriptor: SurfaceDescriptor, state: SurfaceState) -> SurfaceGeneration {
        self.generation = SurfaceGeneration::new(self.generation.raw().saturating_add(1).max(1));
        self.binding = Some(SurfaceBinding {
            generation: self.generation,
            descriptor,
        });
        self.state = state;
        self.generation
    }

    /// First bind, or a bind after detach.
    ///
    /// # Errors
    /// [`SurfaceReject::AlreadyBound`] while active or suspended,
    /// [`SurfaceReject::Revoked`] after destroy, plus descriptor validation.
    pub fn bind(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, SurfaceReject> {
        self.ensure_live()?;
        if matches!(self.state, SurfaceState::Active | SurfaceState::Suspended) {
            return Err(SurfaceReject::AlreadyBound);
        }
        descriptor.validate()?;
        Ok(self.mint(descriptor, SurfaceState::Active))
    }

    /// Applies a new geometry while active. Mints a generation.
    ///
    /// # Errors
    /// [`SurfaceReject::Inactive`] unless active, plus descriptor validation.
    pub fn resize(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, SurfaceReject> {
        self.ensure_live()?;
        if !self.state.accepts_frames() {
            return Err(SurfaceReject::Inactive {
                state: self.state.label(),
            });
        }
        descriptor.validate()?;
        Ok(self.mint(descriptor, SurfaceState::Active))
    }

    /// Puts the surface to sleep. The generation is kept so the same binding can
    /// resume; frames submitted now are rejected.
    ///
    /// # Errors
    /// [`SurfaceReject::Inactive`] unless active.
    pub fn suspend(&mut self) -> Result<(), SurfaceReject> {
        self.ensure_live()?;
        if !self.state.accepts_frames() {
            return Err(SurfaceReject::Inactive {
                state: self.state.label(),
            });
        }
        self.state = SurfaceState::Suspended;
        Ok(())
    }

    /// Wakes a suspended or detached surface. Mints a generation so frames from
    /// before the sleep are stale.
    ///
    /// # Errors
    /// [`SurfaceReject::Inactive`] when unbound, plus descriptor validation.
    pub fn reattach(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, SurfaceReject> {
        self.ensure_live()?;
        if matches!(self.state, SurfaceState::Unbound) {
            return Err(SurfaceReject::NotBound);
        }
        descriptor.validate()?;
        Ok(self.mint(descriptor, SurfaceState::Active))
    }

    /// Binds unconditionally for a recovered view.
    ///
    /// Unlike [`Self::attach`]-style binding this accepts every non-revoked state,
    /// keeps the last descriptor on failure, and always mints a generation so
    /// frames from before a recovery are stale.
    ///
    /// # Errors
    /// [`SurfaceReject::Revoked`] after destroy, plus descriptor validation.
    ///
    /// `stay_suspended` keeps a previously suspended surface asleep after the
    /// rebind, so recovery does not silently resume a background tab.
    pub fn rebind(
        &mut self,
        descriptor: SurfaceDescriptor,
        stay_suspended: bool,
    ) -> Result<SurfaceGeneration, SurfaceReject> {
        self.ensure_live()?;
        descriptor.validate()?;
        let state = if stay_suspended {
            SurfaceState::Suspended
        } else {
            SurfaceState::Active
        };
        Ok(self.mint(descriptor, state))
    }

    /// Drops the native surface. The binding is retained for diagnostics but
    /// mints nothing; the next attach must be a [`Self::bind`].
    ///
    /// # Errors
    /// [`SurfaceReject::Revoked`] after destroy.
    pub fn detach(&mut self) -> Result<(), SurfaceReject> {
        self.ensure_live()?;
        if matches!(self.state, SurfaceState::Unbound) {
            return Err(SurfaceReject::NotBound);
        }
        self.state = SurfaceState::Detached;
        Ok(())
    }

    /// Marks the table revoked (view destroyed).
    pub fn revoke(&mut self) {
        self.state = SurfaceState::Revoked;
    }
}

impl Default for SurfaceTable {
    fn default() -> Self {
        Self::new()
    }
}
