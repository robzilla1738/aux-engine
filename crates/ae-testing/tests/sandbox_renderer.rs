#![forbid(unsafe_code)]

use std::path::PathBuf;

use ae_base::{SiteKey, StoragePartitionId};
use ae_kernel::RendererPool;

fn locate_renderer_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let current_exe = std::env::current_exe()?;
    let deps_dir = current_exe
        .parent()
        .ok_or("test binary has no parent directory")?;
    let target_dir = deps_dir
        .parent()
        .ok_or("deps directory has no parent target profile directory")?;
    let binary = target_dir.join("ae-renderer");
    if !binary.is_file() {
        return Err(format!(
            "ae-renderer binary not found at {}; run `cargo build --workspace` first",
            binary.display()
        )
        .into());
    }
    Ok(binary)
}

#[test]
fn kernel_launches_sandboxed_renderer_via_spare_pool() -> Result<(), Box<dyn std::error::Error>> {
    let renderer_bin = locate_renderer_binary()?;
    let mut pool = RendererPool::new(renderer_bin);

    // Pre-warm an idle sandboxed spare renderer (M0 spare-pool gate).
    pool.warm_spare()?;

    let site = SiteKey::new("https", "example.com")?;
    let partition = StoragePartitionId::new(1);
    let mut renderer = pool.acquire_for_site(partition, site.clone())?;

    assert_eq!(renderer.assigned_site(), Some(&site));
    renderer.ping(0xA0E0_0001)?;

    // Attempting to reassign a site-locked renderer must fail closed.
    let second_site = SiteKey::new("https", "other.example")?;
    let second_token = ae_base::CapabilityToken::new(77).ok_or("non-zero token")?;
    assert!(
        renderer
            .assign_site(partition, second_site, second_token)
            .is_err()
    );

    let status = renderer.shutdown()?;
    assert!(
        status.success(),
        "sandboxed ae-renderer exited non-zero: {status}"
    );
    Ok(())
}
