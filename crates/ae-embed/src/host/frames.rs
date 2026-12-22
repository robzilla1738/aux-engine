//! Frame submission, validation, damage coalescing, and resource leases.
//!
//! A frame is validated against the live surface generation, the committed
//! document, its own layout, and the in-flight bound before the engine touches
//! it. Nothing is copied: the bytes stay the producer's and the
//! [`FrameLease`] is the completion signal that keeps them alive.
//!
//! Retirement rule: a frame's bytes are released when the record is retired
//! (presented and superseded, surface detached, view destroyed) **and** the last
//! lease is dropped. A late frame for an old generation is simply rejected, so
//! it is never presented against a newer geometry.
//!
//! Spec: Aux Engine SPEC §21; Moonshot 03 contract row "Frame delivery"
//! (document and surface generation, frame sequence, damage, resource lease and
//! completion signal; validate dimensions/format/stride/region/ownership; bound
//! in-flight work; coalesce only replaceable updates while accumulating damage).

use std::cell::Cell;
use std::rc::Rc;

use super::error::FrameReject;
use super::ids::{FrameId, SurfaceGeneration, ViewHandle};
use super::surface::{
    ColourSpace, FenceToken, PixelExtent, SurfaceBacking, SurfaceDescriptor, SurfaceState,
};

/// Cross-process GPU buffer and timeline-fence attachment for a contract-3 frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameBacking {
    /// Exported backing handle descriptor (`IoSurface`, `DmaBuf`, or `D3d12Shared`).
    pub handle: SurfaceBacking,
    /// Swapchain buffer slot index (`0..swapchain.buffer_count`).
    pub slot: u8,
    /// Optional fence the GPU must wait on before sampling/overwriting this slot.
    pub acquire_fence: Option<FenceToken>,
    /// Optional monotonic fence signaled when this frame finishes rendering.
    pub signal_fence: Option<FenceToken>,
}

/// Pixel format of a submitted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Straight (non-premultiplied) RGBA, 8 bits per channel.
    Rgba8,
    /// Premultiplied BGRA, 8 bits per channel (the macOS surface order).
    Bgra8Premultiplied,
    /// Linear-light RGBA, 16-bit floats four times.
    Rgba16Float,
}

impl PixelFormat {
    /// Bytes one pixel occupies.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 | Self::Bgra8Premultiplied => 4,
            Self::Rgba16Float => 8,
        }
    }

    /// Whether this format can represent `colour_space` without conversion.
    #[must_use]
    pub const fn represents(self, colour_space: ColourSpace) -> bool {
        match (self, colour_space) {
            (
                Self::Rgba8 | Self::Bgra8Premultiplied,
                ColourSpace::Srgb | ColourSpace::DisplayP3,
            )
            | (Self::Rgba16Float, ColourSpace::LinearSrgb) => true,
            (Self::Rgba16Float, ColourSpace::Srgb | ColourSpace::DisplayP3)
            | (Self::Rgba8 | Self::Bgra8Premultiplied, ColourSpace::LinearSrgb) => false,
        }
    }

    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgba8 => "rgba8",
            Self::Bgra8Premultiplied => "bgra8-premultiplied",
            Self::Rgba16Float => "rgba16-float",
        }
    }
}

/// One damaged rectangle in device pixels, clipped to the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl DamageRect {
    /// Builds a rectangle.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Full-frame damage for an extent.
    #[must_use]
    pub const fn full(extent: PixelExtent) -> Self {
        Self::new(0, 0, extent.width, extent.height)
    }

    /// Left edge.
    #[must_use]
    pub const fn x(self) -> u32 {
        self.x
    }

    /// Top edge.
    #[must_use]
    pub const fn y(self) -> u32 {
        self.y
    }

    /// Width.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Height.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Whether the rectangle covers no pixels.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Whether the rectangle lies fully inside `extent`.
    #[must_use]
    pub const fn fits(self, extent: PixelExtent) -> bool {
        if self.is_empty() {
            return false;
        }
        // Saturating arithmetic keeps the test exact at `u32::MAX` edges.
        let right = self.x.saturating_add(self.width);
        let bottom = self.y.saturating_add(self.height);
        right <= extent.width && bottom <= extent.height
    }

    /// Whether this rectangle touches or overlaps `other`.
    #[must_use]
    pub const fn touches(self, other: Self) -> bool {
        let ax2 = self.x.saturating_add(self.width);
        let ay2 = self.y.saturating_add(self.height);
        let bx2 = other.x.saturating_add(other.width);
        let by2 = other.y.saturating_add(other.height);
        self.x <= bx2 && other.x <= ax2 && self.y <= by2 && other.y <= ay2
    }

    /// Whether `other` lies fully inside this rectangle.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.x.saturating_add(other.width) <= self.x.saturating_add(self.width)
            && other.y.saturating_add(other.height) <= self.y.saturating_add(self.height)
    }
}

/// A frame the host wants presented.
///
/// Built with [`FrameDesc::new`] and the chainable setters; defaults are
/// `Rgba8`, `replaceable = true`, and no damage (which is rejected).
#[derive(Debug, Clone)]
pub struct FrameDesc<'a> {
    document: u64,
    surface_generation: SurfaceGeneration,
    sequence: u64,
    format: PixelFormat,
    extent: PixelExtent,
    stride: usize,
    damage: &'a [DamageRect],
    bytes: &'a [u8],
    replaceable: bool,
    backing: Option<FrameBacking>,
}

impl<'a> FrameDesc<'a> {
    /// Starts a descriptor for `document` on `surface_generation`.
    #[must_use]
    pub const fn new(
        document: u64,
        surface_generation: SurfaceGeneration,
        sequence: u64,
        bytes: &'a [u8],
    ) -> Self {
        Self {
            document,
            surface_generation,
            sequence,
            format: PixelFormat::Rgba8,
            extent: PixelExtent::new(0, 0),
            stride: 0,
            damage: &[],
            bytes,
            replaceable: true,
            backing: None,
        }
    }

    /// Attaches a zero-copy GPU backing handle, swapchain slot, and timeline fences (contract 3).
    #[must_use]
    pub const fn backing(mut self, backing: FrameBacking) -> Self {
        self.backing = Some(backing);
        self
    }

    /// Backing descriptor, when backed by an exported GPU surface.
    #[must_use]
    pub const fn frame_backing(&self) -> Option<FrameBacking> {
        self.backing
    }

    /// Sets the pixel extent and the row stride in bytes.
    #[must_use]
    pub const fn extent(mut self, width: u32, height: u32, stride: usize) -> Self {
        self.extent = PixelExtent::new(width, height);
        self.stride = stride;
        self
    }

    /// Sets the pixel format.
    #[must_use]
    pub const fn format(mut self, format: PixelFormat) -> Self {
        self.format = format;
        self
    }

    /// Sets the damaged regions.
    #[must_use]
    pub const fn damage(mut self, damage: &'a [DamageRect]) -> Self {
        self.damage = damage;
        self
    }

    /// Replaces the producer sequence number.
    #[must_use]
    pub const fn sequence(mut self, sequence: u64) -> Self {
        self.sequence = sequence;
        self
    }

    /// Marks the frame replaceable (`true`, the default) or not.
    ///
    /// Replaceable frames may be coalesced into a newer frame with the damage
    /// accumulated. A non-replaceable frame (for example the first paint of a new
    /// document) always occupies its own in-flight slot.
    #[must_use]
    pub const fn replaceable(mut self, replaceable: bool) -> Self {
        self.replaceable = replaceable;
        self
    }

    /// Frame bytes.
    #[must_use]
    pub const fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Damaged regions.
    #[must_use]
    pub const fn damage_rects(&self) -> &'a [DamageRect] {
        self.damage
    }

    /// Whether the frame may be coalesced into.
    #[must_use]
    pub const fn is_replaceable(&self) -> bool {
        self.replaceable
    }

    /// Pixel extent.
    #[must_use]
    pub const fn pixel_extent(&self) -> PixelExtent {
        self.extent
    }

    /// Document the frame was produced for.
    #[must_use]
    pub const fn document(&self) -> u64 {
        self.document
    }

    /// Surface generation the frame was produced for.
    #[must_use]
    pub const fn surface_generation(&self) -> SurfaceGeneration {
        self.surface_generation
    }
}

/// What a producer needs to generate the next frame.
///
/// Returned by [`Host::frame_request`](super::Host::frame_request) so a host asks
/// the engine for work instead of being called back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRequest {
    /// Committed document the frame must carry.
    pub document: u64,
    /// Surface generation that must be named.
    pub surface: SurfaceGeneration,
    /// Sequence number to submit with.
    pub sequence: u64,
    /// Required frame size in device pixels.
    pub extent: PixelExtent,
    /// Pixel format the surface accepts.
    pub format: PixelFormat,
    /// Surface colour space.
    pub colour_space: ColourSpace,
    /// Damage rectangle the producer should fill in.
    pub damage: DamageRect,
}

impl FrameRequest {
    /// Builds a descriptor carrying exactly this request and `bytes`.
    ///
    /// The returned descriptor has no damage yet; add `self.damage` with
    /// [`FrameDesc::damage`].
    #[must_use]
    pub fn describe<'a>(&self, bytes: &'a [u8]) -> FrameDesc<'a> {
        FrameDesc::new(self.document, self.surface, self.sequence, bytes)
            .extent(
                self.extent.width,
                self.extent.height,
                self.extent.packed_stride(self.format.bytes_per_pixel()),
            )
            .format(self.format)
    }

    /// Byte length `describe` requires for a tightly packed frame.
    #[must_use]
    pub const fn required_len(&self) -> usize {
        self.extent.packed_stride(self.format.bytes_per_pixel()) * self.extent.height as usize
    }
}

/// Result of a successful submission.
#[derive(Debug)]
pub enum SubmitOutcome {
    /// Accepted with a fresh frame ID.
    Accepted(FrameLease),
    /// Coalesced into an in-flight replaceable frame. Its damage grew; no new
    /// slot was consumed.
    Coalesced {
        /// Frame that absorbed this update.
        into: FrameId,
        /// Damage rectangles now accumulated on it.
        damage: usize,
    },
}

/// The completion signal for one in-flight frame.
///
/// Dropping the lease without [`Host::release_frame`](super::Host::release_frame)
/// leaks the accounting, so hosts release explicitly; `Drop` only records that
/// it happened.
#[derive(Debug)]
pub struct FrameLease {
    frame: FrameId,
    epoch: u32,
    view: ViewHandle,
    counts: Rc<Cell<u32>>,
    bytes: usize,
    released: Cell<bool>,
}

impl FrameLease {
    /// Frame this lease covers.
    #[must_use]
    pub const fn frame(&self) -> FrameId {
        self.frame
    }

    /// View that produced the frame.
    #[must_use]
    pub const fn view(&self) -> ViewHandle {
        self.view
    }

    /// Byte length of the frame.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Frame-table epoch the lease was minted in. A lease from an older epoch
    /// no longer names a live record after a recovery.
    #[must_use]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Whether [`Host::release_frame`](super::Host::release_frame) already ran.
    #[must_use]
    pub fn is_released(&self) -> bool {
        self.released.get()
    }

    pub(crate) fn mark_released(&self) -> bool {
        if self.released.get() {
            return false;
        }
        self.released.set(true);
        true
    }

    /// Number of consumers still holding the frame.
    #[must_use]
    pub fn consumers(&self) -> u32 {
        self.counts.get()
    }

    /// Clones the completion signal for another consumer.
    #[must_use]
    pub fn share(&self) -> Self {
        self.counts.set(self.counts.get().saturating_add(1));
        Self {
            frame: self.frame,
            epoch: self.epoch,
            view: self.view,
            counts: Rc::clone(&self.counts),
            bytes: self.bytes,
            released: Cell::new(false),
        }
    }
}

/// Lifecycle of one in-flight frame record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameLife {
    /// Submitted, not yet presented.
    InFlight,
    /// Presented at least once; still lease-held.
    Presented,
    /// Retired by view destroy or surface detach; freed when leases drop.
    Retired,
}

/// One in-flight frame.
#[derive(Debug)]
pub struct FrameRecord {
    id: FrameId,
    document: u64,
    surface_generation: SurfaceGeneration,
    sequence: u64,
    extent: PixelExtent,
    format: PixelFormat,
    damage: Vec<DamageRect>,
    replaceable: bool,
    bytes: usize,
    leases: Rc<Cell<u32>>,
    life: FrameLife,
    slot: Option<u8>,
}

impl FrameRecord {
    /// Frame identity.
    #[must_use]
    pub const fn id(&self) -> FrameId {
        self.id
    }

    /// Document the frame belongs to.
    #[must_use]
    pub const fn document(&self) -> u64 {
        self.document
    }

    /// Surface generation the frame was produced for.
    #[must_use]
    pub const fn surface_generation(&self) -> SurfaceGeneration {
        self.surface_generation
    }

    /// Producer sequence number.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Damage accumulated on the frame.
    #[must_use]
    pub fn damage(&self) -> &[DamageRect] {
        &self.damage
    }

    /// Pixel extent.
    #[must_use]
    pub const fn extent(&self) -> PixelExtent {
        self.extent
    }

    /// Pixel format.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Whether the frame could be coalesced into.
    #[must_use]
    pub const fn is_replaceable(&self) -> bool {
        self.replaceable
    }

    /// Current lifecycle state.
    #[must_use]
    pub const fn life(&self) -> FrameLife {
        self.life
    }

    /// Outstanding lease count.
    #[must_use]
    pub fn consumers(&self) -> u32 {
        self.leases.get()
    }
}

/// Maximum damage rectangles kept per frame before collapsing to full damage.
const MAX_DAMAGE_RECTS: usize = 64;

/// In-flight frame bookkeeping for one view.
#[derive(Debug)]
pub struct FrameTable {
    frames: Vec<FrameRecord>,
    newest_sequence: u64,
    bytes_in_flight: usize,
    next_frame: u64,
    limit: u8,
    epoch: u32,
    slots_in_use: [bool; 4],
    last_signal_fence: u64,
    released_count: u64,
    double_release_rejected: u64,
    zero_copy_frames: u64,
}

impl FrameTable {
    /// Builds a table bounded to `limit` in-flight frames.
    #[must_use]
    pub const fn new(limit: u8) -> Self {
        Self {
            frames: Vec::new(),
            newest_sequence: 0,
            bytes_in_flight: 0,
            next_frame: 0,
            limit,
            epoch: 1,
            slots_in_use: [false; 4],
            last_signal_fence: 0,
            released_count: 0,
            double_release_rejected: 0,
            zero_copy_frames: 0,
        }
    }

    /// Number of frame records released exactly once after retirement.
    #[must_use]
    pub const fn released_count(&self) -> u64 {
        self.released_count
    }

    /// Number of duplicate lease release attempts rejected.
    #[must_use]
    pub const fn double_release_rejected(&self) -> u64 {
        self.double_release_rejected
    }

    /// Number of accepted frames backed by zero-copy GPU handles.
    #[must_use]
    pub const fn zero_copy_frames(&self) -> u64 {
        self.zero_copy_frames
    }

    /// Records a rejected double release.
    pub const fn note_double_release(&mut self) {
        self.double_release_rejected = self.double_release_rejected.saturating_add(1);
    }

    /// Whether swapchain `slot` is currently held by a live frame.
    #[must_use]
    pub fn is_slot_in_use(&self, slot: u8) -> bool {
        self.slots_in_use
            .get(usize::from(slot))
            .copied()
            .unwrap_or(false)
    }

    /// Highest accepted timeline signal fence value.
    #[must_use]
    pub const fn last_signal_fence(&self) -> u64 {
        self.last_signal_fence
    }

    /// Epoch this table is in. Frame IDs restart when the epoch moves, so a lease
    /// must be released in the epoch it was minted.
    #[must_use]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Empty table in the epoch after `previous` (used by recovery).
    #[must_use]
    pub fn next_epoch(limit: u8, previous: u32) -> Self {
        Self {
            epoch: previous.saturating_add(1).max(1),
            ..Self::new(limit)
        }
    }

    /// Configured in-flight bound.
    #[must_use]
    pub const fn limit(&self) -> u8 {
        self.limit
    }

    /// In-flight (not retired) frame count.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.frames
            .iter()
            .filter(|f| f.life != FrameLife::Retired)
            .count()
    }

    /// Bytes held by live frames.
    #[must_use]
    pub const fn bytes_in_flight(&self) -> usize {
        self.bytes_in_flight
    }

    /// Newest accepted sequence number.
    #[must_use]
    pub const fn newest_sequence(&self) -> u64 {
        self.newest_sequence
    }

    /// Records, oldest first.
    #[must_use]
    pub fn records(&self) -> &[FrameRecord] {
        &self.frames
    }

    /// Looks a record up by ID.
    #[must_use]
    pub fn get(&self, frame: FrameId) -> Option<&FrameRecord> {
        self.frames.iter().find(|f| f.id == frame)
    }

    fn get_mut(&mut self, frame: FrameId) -> Option<&mut FrameRecord> {
        self.frames.iter_mut().find(|f| f.id == frame)
    }

    /// Validates `desc` against the live surface and committed document.
    ///
    /// # Errors
    /// Returns the first violated rule as [`FrameReject`].
    pub fn validate(
        &self,
        desc: &FrameDesc<'_>,
        binding: Option<&(SurfaceGeneration, SurfaceDescriptor, SurfaceState)>,
        committed: Option<u64>,
        lost_renderer: Option<u32>,
    ) -> Result<(), FrameReject> {
        let Some((generation, descriptor, state)) = binding else {
            return Err(FrameReject::SurfaceInactive {
                state: SurfaceState::Unbound.label(),
            });
        };
        if !state.accepts_frames() {
            return Err(FrameReject::SurfaceInactive {
                state: state.label(),
            });
        }
        if let Some(pid) = lost_renderer {
            return Err(FrameReject::RendererLost { pid });
        }
        if desc.surface_generation != *generation {
            return Err(FrameReject::StaleSurface {
                used: desc.surface_generation,
                live: Some(*generation),
            });
        }
        if committed != Some(desc.document) {
            return Err(FrameReject::StaleDocument {
                document: desc.document,
                committed,
            });
        }
        if desc.extent.width == 0 || desc.extent.height == 0 {
            return Err(FrameReject::EmptyExtent);
        }
        if desc.extent.width > descriptor.pixel_extent.width
            || desc.extent.height > descriptor.pixel_extent.height
        {
            return Err(FrameReject::OutsideSurface {
                width: desc.extent.width,
                height: desc.extent.height,
                surface_width: descriptor.pixel_extent.width,
                surface_height: descriptor.pixel_extent.height,
            });
        }
        if !desc.format.represents(descriptor.colour_space) {
            return Err(FrameReject::FormatMismatch {
                colour_space: descriptor.colour_space.label(),
            });
        }
        let minimum = desc.extent.packed_stride(desc.format.bytes_per_pixel());
        if desc.stride < minimum {
            return Err(FrameReject::ShortStride {
                stride: desc.stride,
                minimum,
            });
        }
        let required = desc.stride.saturating_mul(desc.extent.height as usize);
        let zero_copy =
            desc.backing.is_some_and(|b| b.handle.is_zero_copy_gpu()) && desc.bytes.is_empty();
        if !zero_copy && desc.bytes.len() != required {
            return Err(FrameReject::LengthMismatch {
                length: desc.bytes.len(),
                required,
            });
        }
        if let Some(backing) = desc.backing {
            let count = descriptor.swapchain.buffer_count;
            if backing.slot >= count {
                return Err(FrameReject::InvalidSlot {
                    slot: backing.slot,
                    count,
                });
            }
            if self.is_slot_in_use(backing.slot) {
                return Err(FrameReject::SlotBusy { slot: backing.slot });
            }
            if let Some(sig) = backing.signal_fence
                && sig.value <= self.last_signal_fence
            {
                return Err(FrameReject::InvalidFence {
                    previous: self.last_signal_fence,
                    supplied: sig.value,
                });
            }
        }
        if desc.damage.is_empty() {
            return Err(FrameReject::EmptyDamage);
        }
        for (index, rect) in desc.damage.iter().enumerate() {
            if !rect.fits(desc.extent) {
                return Err(FrameReject::BadDamage { index });
            }
        }
        if desc.sequence <= self.newest_sequence {
            return Err(FrameReject::OutOfOrder {
                newest: self.newest_sequence,
                supplied: desc.sequence,
            });
        }
        Ok(())
    }

    /// Accepts a validated frame, or coalesces it into the newest replaceable
    /// in-flight frame when the bound is reached.
    ///
    /// Coalescing is only legal when both the in-flight target and the new frame
    /// are replaceable and belong to the same document, generation, and extent;
    /// the target's damage grows instead of being replaced.
    ///
    /// # Errors
    /// [`FrameReject::InFlightLimit`] when the bound is reached and coalescing is
    /// not legal.
    pub fn push(
        &mut self,
        view: ViewHandle,
        desc: &FrameDesc<'_>,
    ) -> Result<SubmitOutcome, FrameReject> {
        if self.in_flight() >= usize::from(self.limit) {
            if desc.replaceable
                && let Some(last) = self
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|f| f.life == FrameLife::InFlight && f.replaceable)
                && last.document == desc.document
                && last.surface_generation == desc.surface_generation
                && last.extent == desc.extent
            {
                accumulate(&mut last.damage, desc.damage, desc.extent);
                self.newest_sequence = desc.sequence;
                let damage = last.damage.len();
                let into = last.id;
                return Ok(SubmitOutcome::Coalesced { into, damage });
            }
            return Err(FrameReject::InFlightLimit { limit: self.limit });
        }
        self.next_frame = self.next_frame.saturating_add(1);
        let id = FrameId::new(self.next_frame);
        self.newest_sequence = desc.sequence;
        let leases = Rc::new(Cell::new(1_u32));
        let bytes = desc.bytes.len();
        let slot = desc.backing.map(|b| b.slot);
        if let Some(slot_idx) = slot
            && let Some(busy) = self.slots_in_use.get_mut(usize::from(slot_idx))
        {
            *busy = true;
        }
        if let Some(backing) = desc.backing {
            if backing.handle.is_zero_copy_gpu() {
                self.zero_copy_frames = self.zero_copy_frames.saturating_add(1);
            }
            if let Some(sig) = backing.signal_fence {
                self.last_signal_fence = sig.value;
            }
        }
        self.bytes_in_flight = self.bytes_in_flight.saturating_add(bytes);
        self.frames.push(FrameRecord {
            id,
            document: desc.document,
            surface_generation: desc.surface_generation,
            sequence: desc.sequence,
            extent: desc.extent,
            format: desc.format,
            damage: desc.damage.to_vec(),
            replaceable: desc.replaceable,
            bytes,
            leases: Rc::clone(&leases),
            life: FrameLife::InFlight,
            slot,
        });
        Ok(SubmitOutcome::Accepted(FrameLease {
            frame: id,
            epoch: self.epoch,
            view,
            counts: leases,
            bytes,
            released: Cell::new(false),
        }))
    }

    /// Marks `frame` presented.
    ///
    /// # Errors
    /// `None` when the frame is unknown; the caller turns that into a rejection.
    pub fn presented(&mut self, frame: FrameId) -> Option<FrameLife> {
        let record = self.get_mut(frame)?;
        if record.life == FrameLife::InFlight {
            record.life = FrameLife::Presented;
        }
        Some(record.life)
    }

    /// Drops one lease from `epoch`. Freed records leave the table and release
    /// their bytes.
    ///
    /// Returns `None` when the frame is unknown **or belongs to an older epoch**,
    /// which is what stops a pre-recovery lease from decrementing a live record
    /// that reused the ID.
    pub fn release(&mut self, frame: FrameId, epoch: u32) -> Option<usize> {
        if epoch != self.epoch {
            return None;
        }
        let record = self.get_mut(frame)?;
        if record.leases.get() > 0 {
            record.leases.set(record.leases.get() - 1);
        }
        if record.leases.get() > 0 || record.life != FrameLife::Retired {
            return None;
        }
        let bytes = record.bytes;
        let slot = record.slot;
        if let Some(slot_idx) = slot
            && let Some(busy) = self.slots_in_use.get_mut(usize::from(slot_idx))
        {
            *busy = false;
        }
        self.released_count = self.released_count.saturating_add(1);
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(bytes);
        self.frames.retain(|f| f.id != frame);
        Some(bytes)
    }

    /// Retires presented frames, keeping lease-held ones alive.
    ///
    /// Returns how many records were retired.
    pub fn retire_presented(&mut self) -> usize {
        let mut retired = 0;
        for record in &mut self.frames {
            if record.life == FrameLife::Presented {
                record.life = FrameLife::Retired;
                retired += 1;
            }
        }
        self.prune();
        retired
    }

    /// Retires every frame and returns them; used on detach and destroy.
    pub fn retire_all(&mut self) -> usize {
        let count = self.frames.len();
        for record in &mut self.frames {
            record.life = FrameLife::Retired;
        }
        self.prune();
        count
    }

    /// Removes retired records with no consumers left.
    pub fn prune(&mut self) {
        let mut freed = 0;
        let mut released = 0_u64;
        let slots = &mut self.slots_in_use;
        self.frames.retain(|f| {
            let drop_now = f.life == FrameLife::Retired && f.leases.get() == 0;
            if drop_now {
                freed += f.bytes;
                released += 1;
                if let Some(slot_idx) = f.slot
                    && let Some(busy) = slots.get_mut(usize::from(slot_idx))
                {
                    *busy = false;
                }
            }
            !drop_now
        });
        self.released_count = self.released_count.saturating_add(released);
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(freed);
    }

    /// All frames were retired or released; the surface generation advanced.
    pub fn reset_sequence(&mut self) {
        self.newest_sequence = 0;
    }
}

impl Default for FrameTable {
    fn default() -> Self {
        Self::new(2)
    }
}

/// Adds `new` rectangles to `into`, merging neighbours and collapsing to full
/// damage once the rectangle budget is exhausted.
fn accumulate(into: &mut Vec<DamageRect>, new: &[DamageRect], extent: PixelExtent) {
    for rect in new {
        if into.iter().any(|existing| existing.contains(*rect)) {
            // Already invalidated: over-invalidating is legal, dropping a
            // rectangle that is not covered is not.
            continue;
        }
        if into.len() >= MAX_DAMAGE_RECTS {
            into.clear();
            into.push(DamageRect::full(extent));
            return;
        }
        into.push(*rect);
    }
}
