#![forbid(unsafe_code)]

//! End-to-end sandboxed GPU process and shared-surface harness (`HOST-09a`).
//!
//! Spawns real `ae-gpu-proc` under `SandboxProfile::Gpu`, drives 10,000
//! zero-copy frames across a 3-buffer swapchain with monotonic timeline fences,
//! verifies cross-process `IOSurface` pixel integrity on macOS arm64, enforces
//! exact-once buffer release, and proves `SIGKILL` recovery never stalls.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use ae_gpu::{BackendKind, Device, ExportedSurfaceHandle, PixelFormat, SharedSurfaceDesc};
use ae_kernel::{GpuBackingKind, GpuService, GpuServiceError};

fn gpu_proc_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Ok(path) = std::env::var("CARGO_BIN_EXE_ae-gpu-proc") {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe()?;
    let deps_dir = exe.parent().ok_or("missing test parent dir")?;
    let target_dir = deps_dir.parent().ok_or("missing target profile dir")?;
    Ok(target_dir.join("ae-gpu-proc"))
}

#[test]
fn sandboxed_gpu_proc_10k_frames_exact_once_and_kill_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let bin = gpu_proc_binary()?;
    let mut service = GpuService::new(bin);
    service.set_timeout(Duration::from_secs(5));

    let pid1 = service.ensure_running()?;
    assert!(pid1 > 0);
    assert!(service.stats().sandbox_enforced);

    // Enforce 3..=4 swapchain buffers per view.
    assert!(service.create_swapchain(1, 64, 64, 2).is_err());
    assert!(service.create_swapchain(1, 64, 64, 5).is_err());

    let chain = service.create_swapchain(1, 64, 64, 3)?;
    assert_eq!(chain.buffer_count, 3);

    // Import cross-process IOSurfaces directly when running on macOS arm64 Metal.
    let imported = if chain.backing_kind == GpuBackingKind::MetalIoSurface {
        assert_eq!(chain.iosurface_ids.len(), 3);
        let dev = Device::new(BackendKind::Metal)?;
        let desc = SharedSurfaceDesc::render_target(64, 64, PixelFormat::Bgra8Unorm);
        let mut list = Vec::with_capacity(3);
        for &id in &chain.iosurface_ids {
            assert_ne!(id, 0);
            list.push(dev.import_shared_surface(ExportedSurfaceHandle::IoSurfaceId(id), desc)?);
        }
        Some((dev, list))
    } else {
        None
    };

    // Drive 10,000 zero-copy frames with monotonic timeline fences and exact-once release.
    let mut last_fence = 0_u64;
    for seq in 1_u64..=10_000 {
        let r = u8::try_from((seq * 17) % 256).unwrap_or(0);
        let g = u8::try_from((seq * 31) % 256).unwrap_or(0);
        let b = u8::try_from((seq * 53) % 256).unwrap_or(0);
        let rgba = [r, g, b, 255];

        let produced = service.produce_frame(1, seq, rgba)?;
        assert_eq!(produced.cpu_copies, 0);
        assert!(
            produced.signaled_value > last_fence,
            "timeline fence must advance monotonically"
        );
        last_fence = produced.signaled_value;

        // Spot-check cross-process zero-copy IOSurface contents for tearing/mismatch.
        if matches!(seq, 1 | 2 | 3 | 5000 | 10_000)
            && let Some((dev, surfaces)) = &imported
        {
            let pixels = dev.read_shared_surface(&surfaces[usize::from(produced.slot)])?;
            // BGRA8Unorm order: [B, G, R, A] across every pixel in the surface.
            let expected = [b, g, r, 255];
            assert_eq!(
                &pixels[0..4],
                &expected,
                "top-left pixel mismatch at frame {seq}"
            );
            let mid = (32 * 64 + 32) * 4;
            assert_eq!(
                &pixels[mid..mid + 4],
                &expected,
                "center pixel mismatch at frame {seq}"
            );
            let end = pixels.len() - 4;
            assert_eq!(
                &pixels[end..end + 4],
                &expected,
                "bottom-right pixel mismatch at frame {seq}"
            );
        }

        service.release_buffer(1, produced.slot, produced.signaled_value)?;
        if seq == 1 {
            // Double release of an already-released buffer slot must fail.
            assert!(matches!(
                service.release_buffer(1, produced.slot, produced.signaled_value),
                Err(GpuServiceError::Invalid(_))
            ));
        }
    }

    let stats = service.stats();
    assert_eq!(stats.frames_produced, 10_000);
    assert_eq!(stats.buffers_released, 10_000);
    assert_eq!(stats.cpu_pixel_copies, 0);
    service.destroy_swapchain(1)?;
    drop(imported);

    // Kill the GPU child directly and verify bounded failure + clean auto-restart.
    let kill_rc = Command::new("kill")
        .args(["-9", &pid1.to_string()])
        .status()?;
    assert!(kill_rc.success());

    let started = Instant::now();
    let chain2 = service.create_swapchain(2, 32, 32, 4);
    assert!(
        chain2.is_err(),
        "first op against killed child must fail fast"
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    let chain_recovered = service.create_swapchain(2, 32, 32, 4)?;
    assert_eq!(chain_recovered.buffer_count, 4);
    let pid2 = service.stats().active_pid;
    assert_ne!(pid2, pid1);
    assert_eq!(service.stats().restarts, 1);
    assert!(service.stats().sandbox_enforced);

    let frame = service.produce_frame(2, 1, [0, 255, 0, 255])?;
    assert_eq!(frame.cpu_copies, 0);
    service.release_buffer(2, frame.slot, frame.signaled_value)?;
    service.destroy_swapchain(2)?;

    // A death the broker has time to notice must be reported too, not hidden
    // behind a silent restart that would lose the caller's swapchains.
    let kill_rc = Command::new("kill")
        .args(["-9", &pid2.to_string()])
        .status()?;
    assert!(kill_rc.success());
    std::thread::sleep(Duration::from_millis(200));
    assert!(matches!(
        service.ensure_running(),
        Err(GpuServiceError::ChildCrashed(_))
    ));
    let pid3 = service.ensure_running()?;
    assert_ne!(pid3, pid2);
    assert_eq!(service.stats().restarts, 2);
    service.shutdown();
    Ok(())
}
