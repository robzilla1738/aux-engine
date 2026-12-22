#![forbid(unsafe_code)]

use std::path::PathBuf;

use ae_base::{SiteKey, StoragePartitionId};
use ae_kernel::RendererPool;

fn locate_renderer_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let current_exe = std::env::current_exe()?;
    for dir in current_exe.ancestors().skip(1) {
        let binary = dir.join("ae-renderer");
        if binary.is_file() {
            return Ok(binary);
        }
    }
    Err(
        "ae-renderer binary not found above the test binary; run `cargo build --workspace` first"
            .into(),
    )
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

#[test]
fn cross_site_frame_gets_its_own_process_and_coordinates() -> Result<(), Box<dyn std::error::Error>>
{
    let renderer_bin = locate_renderer_binary()?;
    let mut session = ae_kernel::IsolatedSession::new(
        renderer_bin,
        StoragePartitionId::new(1),
        "https://a.example.com/",
        ae_kernel::IsolationMode::Site,
    )?;
    let root = session.root_process()?;
    let same_site =
        session.process_for_url("https://b.example.com/app", ae_kernel::IsolationMode::Site)?;
    assert_eq!(same_site, root);

    let cross = session.open_child(
        session.root_frame(),
        "https://other.test/widget",
        ae_kernel::IsolationMode::Site,
        ae_kernel::FrameBox::new(10.0, 20.0, 100.0, 50.0)?,
    )?;
    assert_ne!(cross.process_id, root);
    let same_child = session.open_child(
        session.root_frame(),
        "https://b.example.com/embed",
        ae_kernel::IsolationMode::Site,
        ae_kernel::FrameBox::new(200.0, 20.0, 40.0, 40.0)?,
    )?;
    assert_eq!(same_child.process_id, root);

    let origin_left = session.process_for_url(
        "https://a.example.com/isolated",
        ae_kernel::IsolationMode::Origin,
    )?;
    let origin_right = session.process_for_url(
        "https://b.example.com/isolated",
        ae_kernel::IsolationMode::Origin,
    )?;
    assert_ne!(origin_left, origin_right);
    assert_ne!(origin_left, root);
    assert_ne!(origin_right, root);
    assert_eq!(
        session.process_for_url(
            "https://a.example.com/again",
            ae_kernel::IsolationMode::Origin,
        )?,
        origin_left
    );

    let hit = session.hit_test(15.0, 25.0)?;
    assert_eq!(hit.process_id, cross.process_id);
    assert_eq!(hit.viewport_x.to_bits(), 5.0_f32.to_bits());
    assert_eq!(hit.viewport_y.to_bits(), 5.0_f32.to_bits());
    assert_eq!(hit.content_x.to_bits(), 5.0_f32.to_bits());
    assert_eq!(hit.content_y.to_bits(), 5.0_f32.to_bits());
    assert_eq!(session.hit_test(0.0, 0.0)?.process_id, root);
    let viewport = session.viewport_from_root(cross.frame_id, 15.0, 25.0)?;
    assert_eq!(viewport.x.to_bits(), 5.0_f32.to_bits());
    assert_eq!(viewport.y.to_bits(), 5.0_f32.to_bits());
    let scrolled = session.scroll_frame_at(15.0, 25.0, 4.0, 0.0)?;
    assert_eq!(scrolled.process_id, cross.process_id);
    assert_eq!(scrolled.viewport_x.to_bits(), 5.0_f32.to_bits());
    assert_eq!(scrolled.content_x.to_bits(), 9.0_f32.to_bits());
    let focused = session.focus_next()?;
    assert_eq!(focused.process_id, cross.process_id);

    // Exercise renderer restart: crash the cross-site child renderer and prove
    // that the kernel spawns a distinct replacement process locked to the same
    // site while the root process and same-site child remain alive.
    let crashed_pid = cross.process_id;
    session.ping_process(root, 0x1111)?;
    let (replacement_pid, affected_frames) = session.restart_process(crashed_pid, 0x2222)?;
    assert_ne!(replacement_pid, crashed_pid);
    assert_ne!(replacement_pid, root);
    assert_eq!(affected_frames, vec![cross.frame_id]);
    assert_eq!(session.frame_process(cross.frame_id)?, replacement_pid);
    assert_eq!(session.frame_process(same_child.frame_id)?, root);
    assert!(session.ping_process(crashed_pid, 0x3333).is_err());
    session.ping_process(root, 0x4444)?;
    session.ping_process(replacement_pid, 0x5555)?;

    session.shutdown()?;
    Ok(())
}

#[test]
fn first_frame_5120x2880_arrives_from_sandboxed_child() -> Result<(), Box<dyn std::error::Error>> {
    let renderer_bin = locate_renderer_binary()?;
    let mut session = ae_kernel::IsolatedSession::new(
        renderer_bin,
        StoragePartitionId::new(1),
        "https://fivek.example.com/",
        ae_kernel::IsolationMode::Site,
    )?;
    session.set_extent(ae_kernel::Extent {
        width: 5120,
        height: 2880,
        scale_milli: 1000,
    });
    let root = session.root_frame();
    let mut trace = ae_kernel::Trace::sink();
    let outcome = session.load_in_frame(
        root,
        "https://fivek.example.com/",
        "<!doctype html><html><body style=\"background:#112233\"><h1>5K</h1></body></html>",
        &mut trace,
    )?;
    assert_eq!(outcome.width, 5120);
    assert_eq!(outcome.height, 2880);
    assert_eq!(outcome.pixels.len(), 5120 * 2880 * 4);
    session.shutdown()?;
    Ok(())
}
