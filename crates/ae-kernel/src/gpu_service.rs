//! Sandboxed GPU process broker, exportable shared-surface swapchains, and
//! timeline-fence coordination (`HOST-09a`).
//!
//! Launches `ae-gpu-proc` under [`SandboxProfile::Gpu`]. On macOS arm64 the GPU
//! process owns Metal (`MTLDevice`), allocates 3–4 exportable `IOSurface`
//! textures per view, clears frames on hardware with zero CPU pixel copy, and
//! signals `MTLSharedEvent` timeline fences. On hosts without a hardware
//! exportable backend (e.g. headless Linux CI), the kernel allocates zero-copy
//! shared-memory [`Ring`] slots and passes them over `SCM_RIGHTS` so the child
//! never calls `shm_open` or `memfd_create` — transparently tagged as
//! [`GpuBackingKind::ShmZeroCopy`].
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; GPU role), §7.3 (Surface contract 3),
//! and §13 (Direct bare-metal GPU HAL).

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use ae_ipc::IpcError;
use ae_ipc::shm::Ring;
use ae_sandbox::{SandboxError, SandboxProfile, SandboxedChild, spawn_sandboxed_child};

/// Wire magic identifying GPU service IPC frames (`"AEG1"`).
pub const GPU_MAGIC: [u8; 4] = *b"AEG1";
/// Wire protocol version for GPU service IPC frames.
pub const GPU_VERSION: u16 = 1;
/// Minimum swapchain buffers per view (`HOST-09a`).
pub const MIN_SWAPCHAIN_BUFFERS: u8 = 3;
/// Maximum swapchain buffers per view (`HOST-09a`).
pub const MAX_SWAPCHAIN_BUFFERS: u8 = 4;
/// Maximum error detail bytes echoed back by `ae-gpu-proc`.
pub const MAX_GPU_DETAIL_BYTES: usize = 1024;
/// Default per-request deadline before treating `ae-gpu-proc` as hung.
pub const DEFAULT_GPU_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum pixel bytes per kernel-allocated SHM fallback slot (64 MiB).
pub const MAX_GPU_SHM_SLOT_BYTES: usize = 64 * 1024 * 1024;

const TAG_READY: u8 = 0;
const TAG_CREATE_SWAPCHAIN: u8 = 1;
const TAG_SWAPCHAIN_CREATED: u8 = 2;
const TAG_INSTALL_SHM_SLOT: u8 = 3;
const TAG_SLOT_INSTALLED: u8 = 4;
const TAG_PRODUCE_FRAME: u8 = 5;
const TAG_FRAME_PRODUCED: u8 = 6;
const TAG_RELEASE_BUFFER: u8 = 7;
const TAG_BUFFER_RELEASED: u8 = 8;
const TAG_DESTROY_SWAPCHAIN: u8 = 9;
const TAG_SWAPCHAIN_DESTROYED: u8 = 10;
const TAG_ERROR: u8 = 11;
const TAG_SHUTDOWN: u8 = 12;

/// Backing mechanism actually active inside the GPU process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuBackingKind {
    /// Hardware macOS `IOSurface` + `MTLSharedEvent` owned by `ae-gpu-proc`.
    MetalIoSurface = 1,
    /// Kernel-allocated sealed shared-memory [`Ring`] slots (`SCM_RIGHTS`).
    ShmZeroCopy = 2,
}

impl GpuBackingKind {
    const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::MetalIoSurface),
            2 => Some(Self::ShmZeroCopy),
            _ => None,
        }
    }
}

/// Request sent from the browser kernel to `ae-gpu-proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuRequest {
    /// Creates a 3-to-4-buffer swapchain for `view_id`.
    CreateSwapchain {
        /// Non-zero view identifier.
        view_id: u64,
        /// Pixel width.
        width: u32,
        /// Pixel height.
        height: u32,
        /// `PixelFormat` tag (`0` = `BGRA8Unorm`, `1` = `RGBA8Unorm`).
        format: u8,
        /// Buffer count (`3..=4`).
        buffer_count: u8,
    },
    /// Installs one kernel-allocated SHM slot fd (`SCM_RIGHTS`) for [`GpuBackingKind::ShmZeroCopy`].
    InstallShmSlot {
        /// View identifier.
        view_id: u64,
        /// Slot index (`0..buffer_count`).
        slot: u8,
        /// Slot pixel capacity in bytes.
        byte_len: u32,
        /// Row stride in bytes.
        bytes_per_row: u32,
    },
    /// Renders one synthetic frame into `slot` with zero CPU pixel copy.
    ProduceFrame {
        /// View identifier.
        view_id: u64,
        /// Target buffer slot (`0..buffer_count`).
        slot: u8,
        /// Monotonic frame sequence number.
        frame_seq: u64,
        /// Optional timeline value to wait on before rendering (`0` = no wait).
        wait_fence: u64,
        /// Monotonic timeline value to signal upon completion.
        signal_fence: u64,
        /// Clear color bytes `[r, g, b, a]`.
        rgba: [u8; 4],
    },
    /// Releases `slot` after consumer completion.
    ReleaseBuffer {
        /// View identifier.
        view_id: u64,
        /// Buffer slot index.
        slot: u8,
        /// Fence value observed by the consumer.
        fence_value: u64,
    },
    /// Destroys a view's swapchain and frees all GPU buffers.
    DestroySwapchain {
        /// View identifier.
        view_id: u64,
    },
    /// Graceful child shutdown.
    Shutdown,
}

/// Response sent from `ae-gpu-proc` to the browser kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuResponse {
    /// Startup handshake reporting sandbox status, PID, and active backing.
    Ready {
        /// `true` only when every GPU sandbox self-test probe was denied.
        sandbox_enforced: bool,
        /// Child PID (host-namespace PID recorded by kernel on receipt).
        pid: u32,
        /// Exportable backing mechanism active in this process.
        backing_kind: GpuBackingKind,
    },
    /// Swapchain allocated (`handles` holds `IOSurfaceID`s for Metal or zeros for SHM install).
    SwapchainCreated {
        /// View identifier.
        view_id: u64,
        /// Active backing kind.
        backing_kind: GpuBackingKind,
        /// Hardware row stride in bytes.
        bytes_per_row: u32,
        /// Exported buffer handles (`3..=4`).
        handles: Vec<u32>,
    },
    /// Confirms an SHM slot fd was mapped.
    SlotInstalled {
        /// View identifier.
        view_id: u64,
        /// Slot index.
        slot: u8,
    },
    /// Confirms frame rendering completed and timeline fence signaled.
    FrameProduced {
        /// View identifier.
        view_id: u64,
        /// Slot index.
        slot: u8,
        /// Frame sequence number.
        frame_seq: u64,
        /// Timeline value observed after signaling.
        signaled_value: u64,
        /// GPU execution duration in microseconds.
        gpu_time_us: u64,
        /// CPU pixel copies performed (always `0`).
        cpu_copies: u32,
    },
    /// Confirms buffer release.
    BufferReleased {
        /// View identifier.
        view_id: u64,
        /// Slot index.
        slot: u8,
        /// Fence value released against.
        fence_value: u64,
    },
    /// Confirms swapchain teardown.
    SwapchainDestroyed {
        /// View identifier.
        view_id: u64,
    },
    /// Typed GPU child error.
    Error {
        /// Error code (`1` = invalid, `2` = unavailable, `3` = resource/command).
        code: u8,
        /// Redaction-safe detail.
        detail: String,
    },
}

/// Metadata describing an active view swapchain owned by [`GpuService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuSwapchainInfo {
    /// View identifier.
    pub view_id: u64,
    /// Active backing kind.
    pub backing_kind: GpuBackingKind,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub bytes_per_row: u32,
    /// Buffer count (`3..=4`).
    pub buffer_count: u8,
    /// Exported `IOSurfaceID` handles (empty when backed by kernel-owned SHM rings).
    pub iosurface_ids: Vec<u32>,
}

/// Result of one zero-copy frame production step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuProducedFrame {
    /// View identifier.
    pub view_id: u64,
    /// Swapchain buffer slot written.
    pub slot: u8,
    /// Monotonic frame sequence number.
    pub frame_seq: u64,
    /// Timeline fence value signaled by the GPU.
    pub signaled_value: u64,
    /// Execution time in microseconds.
    pub gpu_time_us: u64,
    /// CPU pixel copies performed (strictly `0`).
    pub cpu_copies: u32,
}

/// Cumulative counters exposed by [`GpuService`] for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuServiceStats {
    /// Number of times `ae-gpu-proc` was launched (initial + restarts).
    pub spawns: u64,
    /// Number of crash/timeout recoveries performed.
    pub restarts: u64,
    /// Total frames produced across views.
    pub frames_produced: u64,
    /// Total buffer slots released exactly once.
    pub buffers_released: u64,
    /// Total CPU pixel copies reported (strictly `0`).
    pub cpu_pixel_copies: u64,
    /// Host-namespace PID of the current GPU child (`0` when stopped).
    pub active_pid: u32,
    /// Whether the active child passed every sandbox self-test probe.
    pub sandbox_enforced: bool,
}

/// Errors produced by [`GpuService`].
#[derive(Debug)]
pub enum GpuServiceError {
    /// Failed to spawn sandboxed `ae-gpu-proc`.
    Sandbox(SandboxError),
    /// IPC transport failure.
    Ipc(IpcError),
    /// Invalid request parameter or contract violation.
    Invalid(&'static str),
    /// GPU child died, timed out, or failed handshake; caller may retry to auto-restart.
    ChildCrashed(String),
    /// GPU child returned a typed error without crashing.
    Remote {
        /// Remote error code.
        code: u8,
        /// Remote detail string.
        detail: String,
    },
    /// Malformed `AEG1` frame bytes.
    Protocol(&'static str),
}

impl fmt::Display for GpuServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sandbox(err) => write!(f, "GPU sandbox error: {err}"),
            Self::Ipc(err) => write!(f, "GPU IPC error: {err}"),
            Self::Invalid(msg) => write!(f, "invalid GPU request: {msg}"),
            Self::ChildCrashed(msg) => write!(f, "GPU process crashed or stalled: {msg}"),
            Self::Remote { code, detail } => write!(f, "GPU error ({code}): {detail}"),
            Self::Protocol(msg) => write!(f, "GPU protocol error: {msg}"),
        }
    }
}

impl std::error::Error for GpuServiceError {}

impl From<SandboxError> for GpuServiceError {
    fn from(err: SandboxError) -> Self {
        Self::Sandbox(err)
    }
}

impl From<IpcError> for GpuServiceError {
    fn from(err: IpcError) -> Self {
        Self::Ipc(err)
    }
}

struct LiveChild {
    child: SandboxedChild,
    backing_kind: GpuBackingKind,
    sandbox_enforced: bool,
}

struct ViewSwapchain {
    info: GpuSwapchainInfo,
    slot_in_use: [bool; 4],
    next_slot: u8,
    shm_rings: Vec<Ring>,
}

/// Trusted kernel broker owning the sandboxed `ae-gpu-proc` child and view swapchains.
pub struct GpuService {
    binary: PathBuf,
    timeout: Duration,
    live: Option<LiveChild>,
    views: HashMap<u64, ViewSwapchain>,
    next_fence: u64,
    stats: GpuServiceStats,
}

impl fmt::Debug for GpuService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuService")
            .field("binary", &self.binary)
            .field("views", &self.views.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl GpuService {
    /// Constructs a lazy broker for `ae-gpu-proc` at `binary`.
    #[must_use]
    pub fn new(binary: PathBuf) -> Self {
        Self {
            binary,
            timeout: DEFAULT_GPU_TIMEOUT,
            live: None,
            views: HashMap::new(),
            next_fence: 1,
            stats: GpuServiceStats::default(),
        }
    }

    /// Sets the bounded per-request IPC deadline so a hung child never stalls input.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Current cumulative diagnostics.
    #[must_use]
    pub const fn stats(&self) -> GpuServiceStats {
        self.stats
    }

    /// Active backing kind if `ae-gpu-proc` is running.
    #[must_use]
    pub fn active_backing(&self) -> Option<GpuBackingKind> {
        self.live.as_ref().map(|live| live.backing_kind)
    }

    /// Starts `ae-gpu-proc` under [`SandboxProfile::Gpu`] if not already running.
    ///
    /// A child that died since the last call is reported once instead of being
    /// replaced silently, because every swapchain it held is gone and the caller
    /// has to rebuild them. The next call starts a new child.
    ///
    /// # Errors
    /// Returns [`GpuServiceError::ChildCrashed`] if the previous child died, or
    /// another [`GpuServiceError`] if spawn or the sandboxed handshake fails.
    pub fn ensure_running(&mut self) -> Result<u32, GpuServiceError> {
        if let Some(live) = self.live.as_mut() {
            if let Ok(None) = live.child.child.try_wait() {
                return Ok(live.child.child.id());
            }
            self.drop_crashed();
            return Err(GpuServiceError::ChildCrashed(
                "GPU child exited; its swapchains are gone".to_owned(),
            ));
        }
        if self.stats.spawns > 0 {
            self.stats.restarts = self.stats.restarts.saturating_add(1);
        }
        let mut child = spawn_sandboxed_child(&self.binary, SandboxProfile::Gpu)?;
        let host_pid = child.child.id();
        let raw = child.channel.recv_raw_within(self.timeout)?;
        while child.channel.take_fd().is_some() {}
        let resp = decode_response(&raw)?;
        let GpuResponse::Ready {
            sandbox_enforced,
            backing_kind,
            ..
        } = resp
        else {
            return Err(GpuServiceError::Protocol("expected Ready handshake"));
        };
        if !sandbox_enforced {
            let mut doomed = child;
            let _ = doomed.child.kill();
            let _ = doomed.child.wait();
            return Err(GpuServiceError::ChildCrashed(
                "ae-gpu-proc failed GPU sandbox self-test".to_owned(),
            ));
        }
        self.stats.spawns = self.stats.spawns.saturating_add(1);
        self.stats.active_pid = host_pid;
        self.stats.sandbox_enforced = sandbox_enforced;
        self.live = Some(LiveChild {
            child,
            backing_kind,
            sandbox_enforced,
        });
        Ok(host_pid)
    }

    /// Allocates a 3-to-4-buffer exportable swapchain for `view_id`.
    ///
    /// # Errors
    /// Returns [`GpuServiceError`] on invalid dimensions/buffer count or child failure.
    pub fn create_swapchain(
        &mut self,
        view_id: u64,
        width: u32,
        height: u32,
        buffer_count: u8,
    ) -> Result<GpuSwapchainInfo, GpuServiceError> {
        if view_id == 0 {
            return Err(GpuServiceError::Invalid("view_id must be non-zero"));
        }
        if width == 0 || height == 0 {
            return Err(GpuServiceError::Invalid("dimensions must be non-zero"));
        }
        if !(MIN_SWAPCHAIN_BUFFERS..=MAX_SWAPCHAIN_BUFFERS).contains(&buffer_count) {
            return Err(GpuServiceError::Invalid("buffer_count must be in 3..=4"));
        }
        let _ = self.ensure_running()?;
        let req = GpuRequest::CreateSwapchain {
            view_id,
            width,
            height,
            format: 0,
            buffer_count,
        };
        let resp = self.send_and_recv(&req, None)?;
        let GpuResponse::SwapchainCreated {
            view_id: got_view,
            backing_kind,
            bytes_per_row,
            handles,
        } = resp
        else {
            return Err(unexpected_response(resp));
        };
        if got_view != view_id {
            return Err(GpuServiceError::Protocol("mismatched view_id"));
        }
        let mut shm_rings = Vec::new();
        if backing_kind == GpuBackingKind::ShmZeroCopy {
            let slot_bytes = usize::try_from(bytes_per_row)
                .ok()
                .and_then(|r| r.checked_mul(usize::try_from(height).ok()?))
                .ok_or(GpuServiceError::Invalid("swapchain size overflow"))?;
            if slot_bytes == 0 || slot_bytes > MAX_GPU_SHM_SLOT_BYTES {
                return Err(GpuServiceError::Invalid("swapchain slot exceeds cap"));
            }
            for slot in 0..buffer_count {
                let ring = Ring::create("ae-gpu-slot", slot_bytes)?;
                let byte_len = u32::try_from(slot_bytes)
                    .map_err(|_| GpuServiceError::Invalid("slot length overflow"))?;
                let install = GpuRequest::InstallShmSlot {
                    view_id,
                    slot,
                    byte_len,
                    bytes_per_row,
                };
                let ack = self.send_and_recv(&install, Some(ring.raw_fd()))?;
                if !matches!(ack, GpuResponse::SlotInstalled { view_id: v, slot: s } if v == view_id && s == slot)
                {
                    return Err(unexpected_response(ack));
                }
                shm_rings.push(ring);
            }
        }
        let info = GpuSwapchainInfo {
            view_id,
            backing_kind,
            width,
            height,
            bytes_per_row,
            buffer_count,
            iosurface_ids: if backing_kind == GpuBackingKind::MetalIoSurface {
                handles
            } else {
                Vec::new()
            },
        };
        self.views.insert(
            view_id,
            ViewSwapchain {
                info: info.clone(),
                slot_in_use: [false; 4],
                next_slot: 0,
                shm_rings,
            },
        );
        Ok(info)
    }

    /// Produces one zero-copy frame on the next free swapchain slot for `view_id`.
    ///
    /// # Errors
    /// Returns [`GpuServiceError`] if the view has no free slot or the GPU child failed.
    pub fn produce_frame(
        &mut self,
        view_id: u64,
        frame_seq: u64,
        rgba: [u8; 4],
    ) -> Result<GpuProducedFrame, GpuServiceError> {
        let slot = {
            let view = self
                .views
                .get_mut(&view_id)
                .ok_or(GpuServiceError::Invalid("unknown view_id"))?;
            let count = view.info.buffer_count;
            let chosen = (0..count)
                .map(|offset| (view.next_slot.wrapping_add(offset)) % count)
                .find(|&cand| !view.slot_in_use[usize::from(cand)])
                .ok_or(GpuServiceError::Invalid("all swapchain slots are busy"))?;
            view.next_slot = (chosen + 1) % count;
            chosen
        };
        let signal_fence = self.next_fence;
        self.next_fence = self.next_fence.saturating_add(1);
        let req = GpuRequest::ProduceFrame {
            view_id,
            slot,
            frame_seq,
            wait_fence: 0,
            signal_fence,
            rgba,
        };
        let resp = self.send_and_recv(&req, None)?;
        let GpuResponse::FrameProduced {
            view_id: got_view,
            slot: got_slot,
            frame_seq: got_seq,
            signaled_value,
            gpu_time_us,
            cpu_copies,
        } = resp
        else {
            return Err(unexpected_response(resp));
        };
        if got_view != view_id || got_slot != slot || got_seq != frame_seq {
            return Err(GpuServiceError::Protocol("mismatched FrameProduced fields"));
        }
        if let Some(view) = self.views.get_mut(&view_id) {
            view.slot_in_use[usize::from(slot)] = true;
            let _ = view.shm_rings.len();
        }
        self.stats.frames_produced = self.stats.frames_produced.saturating_add(1);
        self.stats.cpu_pixel_copies = self
            .stats
            .cpu_pixel_copies
            .saturating_add(u64::from(cpu_copies));
        Ok(GpuProducedFrame {
            view_id,
            slot,
            frame_seq,
            signaled_value,
            gpu_time_us,
            cpu_copies,
        })
    }

    /// Releases `slot` exactly once after consumer presentation.
    ///
    /// # Errors
    /// Returns [`GpuServiceError::Invalid`] if `slot` is not currently held.
    pub fn release_buffer(
        &mut self,
        view_id: u64,
        slot: u8,
        fence_value: u64,
    ) -> Result<(), GpuServiceError> {
        {
            let view = self
                .views
                .get(&view_id)
                .ok_or(GpuServiceError::Invalid("unknown view_id"))?;
            if slot >= view.info.buffer_count || !view.slot_in_use[usize::from(slot)] {
                return Err(GpuServiceError::Invalid("slot is not currently in use"));
            }
        }
        let req = GpuRequest::ReleaseBuffer {
            view_id,
            slot,
            fence_value,
        };
        let resp = self.send_and_recv(&req, None)?;
        if !matches!(
            resp,
            GpuResponse::BufferReleased { view_id: v, slot: s, .. } if v == view_id && s == slot
        ) {
            return Err(unexpected_response(resp));
        }
        if let Some(view) = self.views.get_mut(&view_id) {
            view.slot_in_use[usize::from(slot)] = false;
        }
        self.stats.buffers_released = self.stats.buffers_released.saturating_add(1);
        Ok(())
    }

    /// Destroys a view's swapchain on the GPU child.
    ///
    /// # Errors
    /// Returns [`GpuServiceError`] on child failure.
    pub fn destroy_swapchain(&mut self, view_id: u64) -> Result<(), GpuServiceError> {
        let had = self.views.remove(&view_id).is_some();
        if !had {
            return Ok(());
        }
        if self.live.is_some() {
            let resp = self.send_and_recv(&GpuRequest::DestroySwapchain { view_id }, None)?;
            if !matches!(resp, GpuResponse::SwapchainDestroyed { view_id: v } if v == view_id) {
                return Err(unexpected_response(resp));
            }
        }
        Ok(())
    }

    /// Reads the active child's shared-memory backing bytes for diagnostics/tests.
    #[must_use]
    pub fn shm_slot_bytes(&self, view_id: u64, slot: u8) -> Option<&[u8]> {
        let view = self.views.get(&view_id)?;
        let ring = view.shm_rings.get(usize::from(slot))?;
        Some(ring.slot())
    }

    /// Terminates the active `ae-gpu-proc` cleanly (or drops stale state).
    pub fn shutdown(&mut self) {
        if let Some(mut live) = self.live.take() {
            if let Ok(bytes) = encode_request(&GpuRequest::Shutdown) {
                let _ = live.child.channel.send_raw(&bytes);
            }
            let _ = live.child.child.kill();
            let _ = live.child.child.wait();
        }
        self.views.clear();
        self.stats.active_pid = 0;
        self.stats.sandbox_enforced = false;
    }

    fn send_and_recv(
        &mut self,
        req: &GpuRequest,
        fd: Option<i32>,
    ) -> Result<GpuResponse, GpuServiceError> {
        let encoded = encode_request(req)?;
        let result = (|| -> Result<GpuResponse, GpuServiceError> {
            let live = self
                .live
                .as_mut()
                .ok_or_else(|| GpuServiceError::ChildCrashed("GPU child not running".to_owned()))?;
            if let Some(raw_fd) = fd {
                live.child.channel.send_raw_with_fd(&encoded, raw_fd)?;
            } else {
                live.child.channel.send_raw(&encoded)?;
            }
            let raw = live.child.channel.recv_raw_within(self.timeout)?;
            while live.child.channel.take_fd().is_some() {}
            let _ = live.sandbox_enforced;
            decode_response(&raw)
        })();
        if let Err(
            GpuServiceError::Ipc(_)
            | GpuServiceError::ChildCrashed(_)
            | GpuServiceError::Protocol(_),
        ) = &result
        {
            self.drop_crashed();
            return Err(GpuServiceError::ChildCrashed(result.err().map_or_else(
                || "unknown GPU failure".to_owned(),
                |e| e.to_string(),
            )));
        }
        result
    }

    fn drop_crashed(&mut self) {
        if let Some(mut live) = self.live.take() {
            let _ = live.child.child.kill();
            let _ = live.child.child.wait();
        }
        self.views.clear();
        self.stats.active_pid = 0;
        self.stats.sandbox_enforced = false;
    }
}

impl Drop for GpuService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn unexpected_response(resp: GpuResponse) -> GpuServiceError {
    match resp {
        GpuResponse::Error { code, detail } => GpuServiceError::Remote { code, detail },
        _ => GpuServiceError::Protocol("unexpected GPU response variant"),
    }
}

fn push_header(out: &mut Vec<u8>, tag: u8) {
    out.extend_from_slice(&GPU_MAGIC);
    out.extend_from_slice(&GPU_VERSION.to_le_bytes());
    out.push(tag);
    out.push(0);
}

fn check_header(bytes: &[u8]) -> Result<(u8, &[u8]), GpuServiceError> {
    if bytes.len() < 8 {
        return Err(GpuServiceError::Protocol("truncated AEG1 header"));
    }
    if bytes[0..4] != GPU_MAGIC {
        return Err(GpuServiceError::Protocol("bad AEG1 magic"));
    }
    if u16::from_le_bytes([bytes[4], bytes[5]]) != GPU_VERSION || bytes[7] != 0 {
        return Err(GpuServiceError::Protocol("unsupported AEG1 version"));
    }
    Ok((bytes[6], &bytes[8..]))
}

fn take_u8(rest: &mut &[u8]) -> Result<u8, GpuServiceError> {
    let Some((&b, tail)) = rest.split_first() else {
        return Err(GpuServiceError::Protocol("truncated u8"));
    };
    *rest = tail;
    Ok(b)
}

fn take_u32(rest: &mut &[u8]) -> Result<u32, GpuServiceError> {
    if rest.len() < 4 {
        return Err(GpuServiceError::Protocol("truncated u32"));
    }
    let val = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    *rest = &rest[4..];
    Ok(val)
}

fn take_u64(rest: &mut &[u8]) -> Result<u64, GpuServiceError> {
    if rest.len() < 8 {
        return Err(GpuServiceError::Protocol("truncated u64"));
    }
    let val = u64::from_le_bytes([
        rest[0], rest[1], rest[2], rest[3], rest[4], rest[5], rest[6], rest[7],
    ]);
    *rest = &rest[8..];
    Ok(val)
}

fn ensure_empty(rest: &[u8]) -> Result<(), GpuServiceError> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(GpuServiceError::Protocol("trailing AEG1 bytes"))
    }
}

/// Encodes one [`GpuRequest`] into an `AEG1` binary frame.
///
/// # Errors
/// Returns [`GpuServiceError`] if invariants fail.
pub fn encode_request(req: &GpuRequest) -> Result<Vec<u8>, GpuServiceError> {
    let mut out = Vec::with_capacity(40);
    match req {
        GpuRequest::CreateSwapchain {
            view_id,
            width,
            height,
            format,
            buffer_count,
        } => {
            push_header(&mut out, TAG_CREATE_SWAPCHAIN);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.push(*format);
            out.push(*buffer_count);
        }
        GpuRequest::InstallShmSlot {
            view_id,
            slot,
            byte_len,
            bytes_per_row,
        } => {
            push_header(&mut out, TAG_INSTALL_SHM_SLOT);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
            out.extend_from_slice(&byte_len.to_le_bytes());
            out.extend_from_slice(&bytes_per_row.to_le_bytes());
        }
        GpuRequest::ProduceFrame {
            view_id,
            slot,
            frame_seq,
            wait_fence,
            signal_fence,
            rgba,
        } => {
            push_header(&mut out, TAG_PRODUCE_FRAME);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
            out.extend_from_slice(&frame_seq.to_le_bytes());
            out.extend_from_slice(&wait_fence.to_le_bytes());
            out.extend_from_slice(&signal_fence.to_le_bytes());
            out.extend_from_slice(rgba);
        }
        GpuRequest::ReleaseBuffer {
            view_id,
            slot,
            fence_value,
        } => {
            push_header(&mut out, TAG_RELEASE_BUFFER);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
            out.extend_from_slice(&fence_value.to_le_bytes());
        }
        GpuRequest::DestroySwapchain { view_id } => {
            push_header(&mut out, TAG_DESTROY_SWAPCHAIN);
            out.extend_from_slice(&view_id.to_le_bytes());
        }
        GpuRequest::Shutdown => push_header(&mut out, TAG_SHUTDOWN),
    }
    Ok(out)
}

/// Decodes and validates one `AEG1` [`GpuRequest`] frame.
///
/// # Errors
/// Returns [`GpuServiceError::Protocol`] on malformed frames.
pub fn decode_request(bytes: &[u8]) -> Result<GpuRequest, GpuServiceError> {
    let (tag, mut rest) = check_header(bytes)?;
    let req = match tag {
        TAG_CREATE_SWAPCHAIN => GpuRequest::CreateSwapchain {
            view_id: take_u64(&mut rest)?,
            width: take_u32(&mut rest)?,
            height: take_u32(&mut rest)?,
            format: take_u8(&mut rest)?,
            buffer_count: take_u8(&mut rest)?,
        },
        TAG_INSTALL_SHM_SLOT => GpuRequest::InstallShmSlot {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
            byte_len: take_u32(&mut rest)?,
            bytes_per_row: take_u32(&mut rest)?,
        },
        TAG_PRODUCE_FRAME => GpuRequest::ProduceFrame {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
            frame_seq: take_u64(&mut rest)?,
            wait_fence: take_u64(&mut rest)?,
            signal_fence: take_u64(&mut rest)?,
            rgba: [
                take_u8(&mut rest)?,
                take_u8(&mut rest)?,
                take_u8(&mut rest)?,
                take_u8(&mut rest)?,
            ],
        },
        TAG_RELEASE_BUFFER => GpuRequest::ReleaseBuffer {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
            fence_value: take_u64(&mut rest)?,
        },
        TAG_DESTROY_SWAPCHAIN => GpuRequest::DestroySwapchain {
            view_id: take_u64(&mut rest)?,
        },
        TAG_SHUTDOWN => GpuRequest::Shutdown,
        _ => return Err(GpuServiceError::Protocol("unknown AEG1 request tag")),
    };
    ensure_empty(rest)?;
    Ok(req)
}

/// Encodes one [`GpuResponse`] into an `AEG1` binary frame.
///
/// # Errors
/// Returns [`GpuServiceError`] if `handles` exceeds `MAX_SWAPCHAIN_BUFFERS` or `detail` exceeds `MAX_GPU_DETAIL_BYTES`.
pub fn encode_response(resp: &GpuResponse) -> Result<Vec<u8>, GpuServiceError> {
    let mut out = Vec::with_capacity(48);
    match resp {
        GpuResponse::Ready {
            sandbox_enforced,
            pid,
            backing_kind,
        } => {
            push_header(&mut out, TAG_READY);
            out.push(u8::from(*sandbox_enforced));
            out.extend_from_slice(&pid.to_le_bytes());
            out.push(*backing_kind as u8);
        }
        GpuResponse::SwapchainCreated {
            view_id,
            backing_kind,
            bytes_per_row,
            handles,
        } => {
            if handles.len() > usize::from(MAX_SWAPCHAIN_BUFFERS) {
                return Err(GpuServiceError::Invalid("too many swapchain handles"));
            }
            push_header(&mut out, TAG_SWAPCHAIN_CREATED);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*backing_kind as u8);
            out.extend_from_slice(&bytes_per_row.to_le_bytes());
            out.push(u8::try_from(handles.len()).unwrap_or(0));
            for handle in handles {
                out.extend_from_slice(&handle.to_le_bytes());
            }
        }
        GpuResponse::SlotInstalled { view_id, slot } => {
            push_header(&mut out, TAG_SLOT_INSTALLED);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
        }
        GpuResponse::FrameProduced {
            view_id,
            slot,
            frame_seq,
            signaled_value,
            gpu_time_us,
            cpu_copies,
        } => {
            push_header(&mut out, TAG_FRAME_PRODUCED);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
            out.extend_from_slice(&frame_seq.to_le_bytes());
            out.extend_from_slice(&signaled_value.to_le_bytes());
            out.extend_from_slice(&gpu_time_us.to_le_bytes());
            out.extend_from_slice(&cpu_copies.to_le_bytes());
        }
        GpuResponse::BufferReleased {
            view_id,
            slot,
            fence_value,
        } => {
            push_header(&mut out, TAG_BUFFER_RELEASED);
            out.extend_from_slice(&view_id.to_le_bytes());
            out.push(*slot);
            out.extend_from_slice(&fence_value.to_le_bytes());
        }
        GpuResponse::SwapchainDestroyed { view_id } => {
            push_header(&mut out, TAG_SWAPCHAIN_DESTROYED);
            out.extend_from_slice(&view_id.to_le_bytes());
        }
        GpuResponse::Error { code, detail } => {
            let truncated_len = detail.len().min(MAX_GPU_DETAIL_BYTES);
            let mut end = truncated_len;
            while end > 0 && !detail.is_char_boundary(end) {
                end -= 1;
            }
            push_header(&mut out, TAG_ERROR);
            out.push(*code);
            out.extend_from_slice(&u32::try_from(end).unwrap_or(0).to_le_bytes());
            out.extend_from_slice(&detail.as_bytes()[..end]);
        }
    }
    Ok(out)
}

/// Decodes and validates one `AEG1` [`GpuResponse`] frame.
///
/// # Errors
/// Returns [`GpuServiceError::Protocol`] on malformed frames.
pub fn decode_response(bytes: &[u8]) -> Result<GpuResponse, GpuServiceError> {
    let (tag, mut rest) = check_header(bytes)?;
    let decoded = match tag {
        TAG_READY => {
            let enforced = match take_u8(&mut rest)? {
                0 => false,
                1 => true,
                _ => return Err(GpuServiceError::Protocol("invalid Ready bool")),
            };
            let pid = take_u32(&mut rest)?;
            let backing_kind = GpuBackingKind::from_u8(take_u8(&mut rest)?)
                .ok_or(GpuServiceError::Protocol("unknown backing kind"))?;
            GpuResponse::Ready {
                sandbox_enforced: enforced,
                pid,
                backing_kind,
            }
        }
        TAG_SWAPCHAIN_CREATED => {
            let view_id = take_u64(&mut rest)?;
            let backing_kind = GpuBackingKind::from_u8(take_u8(&mut rest)?)
                .ok_or(GpuServiceError::Protocol("unknown backing kind"))?;
            let bytes_per_row = take_u32(&mut rest)?;
            let count = take_u8(&mut rest)?;
            if count > MAX_SWAPCHAIN_BUFFERS {
                return Err(GpuServiceError::Protocol("too many swapchain handles"));
            }
            let mut handles = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                handles.push(take_u32(&mut rest)?);
            }
            GpuResponse::SwapchainCreated {
                view_id,
                backing_kind,
                bytes_per_row,
                handles,
            }
        }
        TAG_SLOT_INSTALLED => GpuResponse::SlotInstalled {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
        },
        TAG_FRAME_PRODUCED => GpuResponse::FrameProduced {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
            frame_seq: take_u64(&mut rest)?,
            signaled_value: take_u64(&mut rest)?,
            gpu_time_us: take_u64(&mut rest)?,
            cpu_copies: take_u32(&mut rest)?,
        },
        TAG_BUFFER_RELEASED => GpuResponse::BufferReleased {
            view_id: take_u64(&mut rest)?,
            slot: take_u8(&mut rest)?,
            fence_value: take_u64(&mut rest)?,
        },
        TAG_SWAPCHAIN_DESTROYED => GpuResponse::SwapchainDestroyed {
            view_id: take_u64(&mut rest)?,
        },
        TAG_ERROR => {
            let code = take_u8(&mut rest)?;
            let len = usize::try_from(take_u32(&mut rest)?)
                .map_err(|_| GpuServiceError::Protocol("error length overflow"))?;
            if len > MAX_GPU_DETAIL_BYTES || rest.len() < len {
                return Err(GpuServiceError::Protocol("truncated error detail"));
            }
            let detail = std::str::from_utf8(&rest[..len])
                .map_err(|_| GpuServiceError::Protocol("non-UTF-8 error detail"))?
                .to_owned();
            rest = &rest[len..];
            GpuResponse::Error { code, detail }
        }
        _ => return Err(GpuServiceError::Protocol("unknown AEG1 response tag")),
    };
    ensure_empty(rest)?;
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aeg1_round_trips_and_rejects_corrupt_frames() -> Result<(), GpuServiceError> {
        let reqs = [
            GpuRequest::CreateSwapchain {
                view_id: 1,
                width: 128,
                height: 72,
                format: 0,
                buffer_count: 3,
            },
            GpuRequest::InstallShmSlot {
                view_id: 1,
                slot: 2,
                byte_len: 1024,
                bytes_per_row: 64,
            },
            GpuRequest::ProduceFrame {
                view_id: 1,
                slot: 0,
                frame_seq: 9,
                wait_fence: 0,
                signal_fence: 10,
                rgba: [10, 20, 30, 255],
            },
            GpuRequest::ReleaseBuffer {
                view_id: 1,
                slot: 0,
                fence_value: 10,
            },
            GpuRequest::DestroySwapchain { view_id: 1 },
            GpuRequest::Shutdown,
        ];
        for req in reqs {
            assert_eq!(decode_request(&encode_request(&req)?)?, req);
        }
        let resps = [
            GpuResponse::Ready {
                sandbox_enforced: true,
                pid: 42,
                backing_kind: GpuBackingKind::MetalIoSurface,
            },
            GpuResponse::SwapchainCreated {
                view_id: 1,
                backing_kind: GpuBackingKind::MetalIoSurface,
                bytes_per_row: 512,
                handles: vec![11, 12, 13],
            },
            GpuResponse::SlotInstalled {
                view_id: 1,
                slot: 1,
            },
            GpuResponse::FrameProduced {
                view_id: 1,
                slot: 0,
                frame_seq: 9,
                signaled_value: 10,
                gpu_time_us: 75,
                cpu_copies: 0,
            },
            GpuResponse::BufferReleased {
                view_id: 1,
                slot: 0,
                fence_value: 10,
            },
            GpuResponse::SwapchainDestroyed { view_id: 1 },
            GpuResponse::Error {
                code: 3,
                detail: "boom".to_owned(),
            },
        ];
        for resp in resps {
            assert_eq!(decode_response(&encode_response(&resp)?)?, resp);
        }
        assert!(decode_request(b"BAD!1234").is_err());
        assert!(decode_response(b"AEG1\x01\x00\x63\x00").is_err());
        Ok(())
    }
}
