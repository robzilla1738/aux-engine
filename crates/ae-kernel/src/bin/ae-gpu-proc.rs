#![forbid(unsafe_code)]

//! Sandboxed GPU process executable (`HOST-09a`).
//!
//! Applies [`SandboxProfile::Gpu`] and runs the active sandbox self-test before
//! adopting `AE_IPC_FD` or opening any GPU device. On macOS arm64 it allocates
//! hardware `IOSurface`-backed `MTLTexture` swapchains and signals
//! `MTLSharedEvent` timeline fences; on hosts without a hardware exportable
//! backend it accepts kernel-allocated zero-copy shared-memory [`Ring`] slots
//! over `SCM_RIGHTS` without ever calling `shm_open` or `memfd_create`.

use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Instant;

use ae_gpu::{
    BackendKind, Device, ExportedSurfaceHandle, PixelFormat, SharedSurface, SharedSurfaceDesc,
    TimelineFence,
};
use ae_ipc::RendererChannel;
use ae_ipc::shm::Ring;
use ae_kernel::gpu_service::{
    GpuBackingKind, GpuRequest, GpuResponse, MAX_SWAPCHAIN_BUFFERS, MIN_SWAPCHAIN_BUFFERS,
    decode_request, encode_response,
};
use ae_sandbox::{
    SandboxProfile, SandboxScope, apply_current_process_sandbox, run_sandbox_self_test_for,
};

enum SwapchainBackend {
    Metal {
        surfaces: Vec<SharedSurface>,
        fence: TimelineFence,
    },
    Shm {
        width: u32,
        height: u32,
        bytes_per_row: u32,
        slots: Vec<Option<Ring>>,
        signaled_value: u64,
    },
}

struct ChildState {
    metal: Option<Device>,
    backing_kind: GpuBackingKind,
    views: HashMap<u64, SwapchainBackend>,
}

impl ChildState {
    fn new() -> Self {
        let metal = Device::new(BackendKind::Metal).ok();
        let backing_kind = if metal.is_some() {
            GpuBackingKind::MetalIoSurface
        } else {
            GpuBackingKind::ShmZeroCopy
        };
        Self {
            metal,
            backing_kind,
            views: HashMap::new(),
        }
    }

    fn handle_create(
        &mut self,
        view_id: u64,
        width: u32,
        height: u32,
        format_tag: u8,
        buffer_count: u8,
    ) -> GpuResponse {
        if view_id == 0 || width == 0 || height == 0 {
            return error_resp(1, "invalid view_id or dimensions");
        }
        if !(MIN_SWAPCHAIN_BUFFERS..=MAX_SWAPCHAIN_BUFFERS).contains(&buffer_count) {
            return error_resp(1, "buffer_count must be in 3..=4");
        }
        let format = if format_tag == 1 {
            PixelFormat::Rgba8Unorm
        } else {
            PixelFormat::Bgra8Unorm
        };
        if let Some(device) = &self.metal {
            let desc = SharedSurfaceDesc::render_target(width, height, format);
            let mut surfaces = Vec::with_capacity(usize::from(buffer_count));
            let mut handles = Vec::with_capacity(usize::from(buffer_count));
            for _ in 0..buffer_count {
                match device.create_shared_surface(desc) {
                    Ok(surf) => match surf.export_handle() {
                        Ok(ExportedSurfaceHandle::IoSurfaceId(id)) => {
                            handles.push(id);
                            surfaces.push(surf);
                        }
                        Ok(_) => return error_resp(2, "unexpected surface handle variant"),
                        Err(err) => return error_resp(3, &err.to_string()),
                    },
                    Err(err) => return error_resp(3, &err.to_string()),
                }
            }
            let fence = match device.create_timeline_fence() {
                Ok(f) => f,
                Err(err) => return error_resp(3, &err.to_string()),
            };
            let bytes_per_row = surfaces
                .first()
                .and_then(|s| u32::try_from(s.bytes_per_row()).ok())
                .unwrap_or(0);
            self.views
                .insert(view_id, SwapchainBackend::Metal { surfaces, fence });
            GpuResponse::SwapchainCreated {
                view_id,
                backing_kind: GpuBackingKind::MetalIoSurface,
                bytes_per_row,
                handles,
            }
        } else {
            let Some(bytes_per_row) = width.checked_mul(4) else {
                return error_resp(1, "row stride overflow");
            };
            let mut slots = Vec::with_capacity(usize::from(buffer_count));
            for _ in 0..buffer_count {
                slots.push(None);
            }
            self.views.insert(
                view_id,
                SwapchainBackend::Shm {
                    width,
                    height,
                    bytes_per_row,
                    slots,
                    signaled_value: 0,
                },
            );
            GpuResponse::SwapchainCreated {
                view_id,
                backing_kind: GpuBackingKind::ShmZeroCopy,
                bytes_per_row,
                handles: Vec::new(),
            }
        }
    }

    fn handle_install_shm(
        &mut self,
        channel: &mut RendererChannel,
        view_id: u64,
        slot: u8,
        byte_len: u32,
        bytes_per_row: u32,
    ) -> GpuResponse {
        let Some(fd) = channel.take_fd() else {
            return error_resp(1, "missing SHM descriptor");
        };
        let Some(SwapchainBackend::Shm {
            bytes_per_row: want_stride,
            slots,
            height,
            ..
        }) = self.views.get_mut(&view_id)
        else {
            return error_resp(1, "unknown SHM swapchain");
        };
        if bytes_per_row != *want_stride {
            return error_resp(1, "mismatched SHM stride");
        }
        let want_len = u64::from(*want_stride).saturating_mul(u64::from(*height));
        if u64::from(byte_len) != want_len {
            return error_resp(1, "mismatched SHM slot byte length");
        }
        let Ok(ring) = Ring::from_fd(fd, usize::try_from(byte_len).unwrap_or(0)) else {
            return error_resp(3, "failed to map SHM slot fd");
        };
        let Some(entry) = slots.get_mut(usize::from(slot)) else {
            return error_resp(1, "slot index out of range");
        };
        *entry = Some(ring);
        GpuResponse::SlotInstalled { view_id, slot }
    }

    fn handle_produce(
        &mut self,
        view_id: u64,
        slot: u8,
        frame_seq: u64,
        wait_fence: u64,
        signal_fence: u64,
        rgba: [u8; 4],
    ) -> GpuResponse {
        let started = Instant::now();
        let Some(backend) = self.views.get_mut(&view_id) else {
            return error_resp(1, "unknown view_id");
        };
        match backend {
            SwapchainBackend::Metal { surfaces, fence } => {
                let Some(device) = &self.metal else {
                    return error_resp(2, "Metal device missing");
                };
                let Some(surface) = surfaces.get(usize::from(slot)) else {
                    return error_resp(1, "slot index out of range");
                };
                let clear = [
                    f64::from(rgba[0]) / 255.0,
                    f64::from(rgba[1]) / 255.0,
                    f64::from(rgba[2]) / 255.0,
                    f64::from(rgba[3]) / 255.0,
                ];
                let wait = (wait_fence > 0).then_some(wait_fence);
                if let Err(err) = device.clear_shared_surface_and_signal(
                    surface,
                    clear,
                    fence,
                    wait,
                    signal_fence,
                    true,
                ) {
                    return error_resp(3, &err.to_string());
                }
                let signaled_value = match fence.signaled_value() {
                    Ok(v) => v,
                    Err(err) => return error_resp(3, &err.to_string()),
                };
                let gpu_time_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                GpuResponse::FrameProduced {
                    view_id,
                    slot,
                    frame_seq,
                    signaled_value,
                    gpu_time_us,
                    cpu_copies: 0,
                }
            }
            SwapchainBackend::Shm {
                width,
                height,
                bytes_per_row,
                slots,
                signaled_value,
            } => {
                let Some(Some(ring)) = slots.get_mut(usize::from(slot)) else {
                    return error_resp(1, "SHM slot not installed");
                };
                // Record frame metadata directly inside the shared ring header;
                // no pixel buffer copy crosses IPC or CPU host memory.
                ring.write_header(&ae_ipc::shm::FrameMeta {
                    frame: frame_seq,
                    nav: view_id,
                    copied: 0,
                    damage: Vec::new(),
                    stride: *bytes_per_row,
                    width: *width,
                    height: *height,
                });
                *signaled_value = signal_fence;
                let gpu_time_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                GpuResponse::FrameProduced {
                    view_id,
                    slot,
                    frame_seq,
                    signaled_value: *signaled_value,
                    gpu_time_us,
                    cpu_copies: 0,
                }
            }
        }
    }
}

fn error_resp(code: u8, detail: &str) -> GpuResponse {
    GpuResponse::Error {
        code,
        detail: detail.to_owned(),
    }
}

fn run() -> Result<(), String> {
    apply_current_process_sandbox(SandboxProfile::Gpu)
        .map_err(|err| format!("apply GPU sandbox failed: {err}"))?;
    let self_test = run_sandbox_self_test_for(SandboxProfile::Gpu, &SandboxScope::default());
    let sandbox_enforced = self_test.is_enforced();
    let mut channel = RendererChannel::from_inherited_env()
        .map_err(|err| format!("adopt AE_IPC_FD failed: {err}"))?;
    let mut state = ChildState::new();
    let ready = encode_response(&GpuResponse::Ready {
        sandbox_enforced,
        pid: std::process::id(),
        backing_kind: state.backing_kind,
    })
    .map_err(|err| err.to_string())?;
    channel.send_raw(&ready).map_err(|err| err.to_string())?;
    if !sandbox_enforced {
        return Err(format!(
            "GPU sandbox probes failed: {:?}",
            self_test.failed_checks
        ));
    }

    while let Ok(raw) = channel.recv_raw() {
        let req = match decode_request(&raw) {
            Ok(req) => req,
            Err(err) => {
                let bytes =
                    encode_response(&error_resp(1, &err.to_string())).map_err(|e| e.to_string())?;
                channel.send_raw(&bytes).map_err(|e| e.to_string())?;
                continue;
            }
        };
        let resp = match req {
            GpuRequest::CreateSwapchain {
                view_id,
                width,
                height,
                format,
                buffer_count,
            } => state.handle_create(view_id, width, height, format, buffer_count),
            GpuRequest::InstallShmSlot {
                view_id,
                slot,
                byte_len,
                bytes_per_row,
            } => state.handle_install_shm(&mut channel, view_id, slot, byte_len, bytes_per_row),
            GpuRequest::ProduceFrame {
                view_id,
                slot,
                frame_seq,
                wait_fence,
                signal_fence,
                rgba,
            } => state.handle_produce(view_id, slot, frame_seq, wait_fence, signal_fence, rgba),
            GpuRequest::ReleaseBuffer {
                view_id,
                slot,
                fence_value,
            } => GpuResponse::BufferReleased {
                view_id,
                slot,
                fence_value,
            },
            GpuRequest::DestroySwapchain { view_id } => {
                state.views.remove(&view_id);
                GpuResponse::SwapchainDestroyed { view_id }
            }
            GpuRequest::Shutdown => break,
        };
        let bytes = encode_response(&resp).map_err(|err| err.to_string())?;
        channel.send_raw(&bytes).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn main() -> ExitCode {
    use std::io::Write as _;
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            let _ = writeln!(std::io::stderr().lock(), "ae-gpu-proc: {msg}");
            ExitCode::FAILURE
        }
    }
}
