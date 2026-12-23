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

fn locate_binary(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let current_exe = std::env::current_exe()?;
    for dir in current_exe.ancestors().skip(1) {
        let binary = dir.join(name);
        if binary.is_file() {
            return Ok(binary);
        }
    }
    Err(format!("{name} binary not found above the test binary; build it first").into())
}

fn make_bmp_1x1(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut out = vec![0_u8; 58];
    out[0..2].copy_from_slice(b"BM");
    out[2..6].copy_from_slice(&58_u32.to_le_bytes());
    out[10..14].copy_from_slice(&54_u32.to_le_bytes());
    out[14..18].copy_from_slice(&40_u32.to_le_bytes());
    out[18..22].copy_from_slice(&1_i32.to_le_bytes());
    out[22..26].copy_from_slice(&1_i32.to_le_bytes());
    out[26..28].copy_from_slice(&1_u16.to_le_bytes());
    out[28..30].copy_from_slice(&24_u16.to_le_bytes());
    out[34..38].copy_from_slice(&4_u32.to_le_bytes());
    // 24-bit BGR pixel padded to 4-byte row stride.
    out[54] = b;
    out[55] = g;
    out[56] = r;
    out
}

fn make_minimal_pdf(text: &str) -> Vec<u8> {
    let content = format!("0 0 100 100 re f BT /F1 12 Tf 10 20 Td ({text}) Tj ET");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for (idx, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// `kill` returns before the process is gone (on Linux the worker dies through its
/// PID namespace supervisor), so it may still answer for a moment, and correctly.
/// The first decode it no longer answers must report the crash.
fn kill_decoder_and_await_crash(
    decoder: &mut ae_kernel::DecoderService,
    pid: u32,
    bmp: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let status = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()?;
    assert!(status.success(), "kill -9 on ae-decoder failed");
    let started = std::time::Instant::now();
    loop {
        match decoder.decode_image(bmp) {
            Ok(image) => assert_eq!(image.pixels, [0x12, 0x34, 0x56, 0xFF]),
            Err(ae_kernel::DecoderError::Crashed { .. }) => return Ok(()),
            Err(other) => return Err(other.into()),
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "a killed decoder must be reported as crashed"
        );
    }
}

#[test]
fn decoder_role_decodes_via_shm_and_recovers_from_crash_without_killing_tab()
-> Result<(), Box<dyn std::error::Error>> {
    let renderer_bin = locate_renderer_binary()?;
    let decoder_bin = locate_binary("ae-decoder")?;

    let mut pool = RendererPool::new(renderer_bin);
    pool.warm_spare()?;
    let site = SiteKey::new("https", "media.example")?;
    let mut tab = pool.acquire_for_site(StoragePartitionId::new(1), site)?;
    tab.ping(0xDEC0_0001)?;

    let mut decoder = ae_kernel::DecoderService::new(decoder_bin);
    let pid1 = decoder.warm()?;

    let bmp = make_bmp_1x1(0x12, 0x34, 0x56);
    let image = decoder.decode_image(&bmp)?;
    assert_eq!((image.width, image.height), (1, 1));
    assert_eq!(image.pixels, [0x12, 0x34, 0x56, 0xFF]);

    let pdf = make_minimal_pdf("Hello Decoder");
    let text = decoder.extract_pdf_text(&pdf)?;
    assert!(
        text.contains("Hello Decoder"),
        "unexpected pdf text: {text:?}"
    );
    let page = decoder.render_pdf_page(&pdf, 0, 50)?;
    assert_eq!((page.width, page.height), (50, 50));
    assert_eq!(page.pixels.len(), 50 * 50 * 4);

    // Exercise kernel-side output SHM growth via NeedBuffer (> 1 MiB initial slot).
    let large_page = decoder.render_pdf_page(&pdf, 0, 600)?;
    assert_eq!((large_page.width, large_page.height), (600, 600));
    assert_eq!(large_page.pixels.len(), 600 * 600 * 4);

    let mut ttf = [0_u8; 12];
    ttf[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    ttf[4..6].copy_from_slice(&9_u16.to_be_bytes());
    let font = decoder.validate_font(&ttf)?;
    assert_eq!(font.format, "ttf");
    assert_eq!(font.table_count, 9);

    // Malformed payloads and unsupported media roles return typed errors without crashing.
    assert!(matches!(
        decoder.decode_image(b"not an image"),
        Err(ae_kernel::DecoderError::Decode {
            code: ae_kernel::DecoderErrorCode::InvalidInput,
            ..
        })
    ));
    assert!(matches!(
        decoder.validate_font(b"bad"),
        Err(ae_kernel::DecoderError::Decode {
            code: ae_kernel::DecoderErrorCode::InvalidInput,
            ..
        })
    ));
    assert!(matches!(
        decoder.decode_audio(b"ogg"),
        Err(ae_kernel::DecoderError::Decode {
            code: ae_kernel::DecoderErrorCode::UnsupportedFormat,
            ..
        })
    ));
    assert!(matches!(
        decoder.decode_video(b"mp4"),
        Err(ae_kernel::DecoderError::Decode {
            code: ae_kernel::DecoderErrorCode::UnsupportedFormat,
            ..
        })
    ));
    assert_eq!(decoder.child_pid(), Some(pid1));

    // Kill the decoder child with SIGKILL: exactly one decode fails, the tab stays
    // healthy, and the next decode automatically spawns a fresh sandboxed child.
    kill_decoder_and_await_crash(&mut decoder, pid1, &bmp)?;
    tab.ping(0xDEC0_0002)?;

    let recovered = decoder.decode_image(&bmp)?;
    assert_eq!(recovered.pixels, [0x12, 0x34, 0x56, 0xFF]);
    let pid2 = decoder.child_pid().ok_or("missing restarted decoder pid")?;
    assert_ne!(pid2, pid1);
    let stats = decoder.stats();
    assert_eq!(stats.crashes, 1);
    assert_eq!(stats.restarts, 1);

    decoder.shutdown()?;
    let tab_status = tab.shutdown()?;
    assert!(tab_status.success());
    Ok(())
}

/// HOST-12 live caller: a real page render decodes its raster image inside
/// the sandboxed `ae-decoder` process (the page pipeline's decode hook is
/// installed exactly as the shells install it), and a hostile image that the
/// decoder rejects costs only that image, never the page.
fn svg_square(fill: &str) -> Vec<u8> {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40" fill="{fill}"/></svg>"#
    )
    .into_bytes()
}

#[test]
fn page_image_decodes_in_the_sandboxed_decoder_process() -> Result<(), Box<dyn std::error::Error>> {
    let decoder_bin = locate_binary("ae-decoder")?;
    assert!(
        ae_shell_headless::install_sandboxed_image_decoding(decoder_bin),
        "this test must be the process-wide installer"
    );

    // Serve the image over plain loopback HTTP so the page loader takes its
    // real subresource path.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let bmp = make_bmp_1x1(0xE1, 0x10, 0x22);
    let server = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut sink = [0_u8; 2048];
            let _ = stream.read(&mut sink);
            let head = String::from_utf8_lossy(&sink);
            let path = head.split_whitespace().nth(1).unwrap_or_default();
            let (content_type, body): (&str, Vec<u8>) = match path {
                "/bad.bmp" => ("image/bmp", b"this is not an image at all".to_vec()),
                "/green.svg" => ("image/svg+xml", svg_square("#00ff00")),
                "/blue.svg" => ("image/svg+xml", svg_square("#0000ff")),
                _ => ("image/bmp", bmp.clone()),
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        }
    });

    let (ok_before, fail_before) = ae_shell_headless::sandboxed_decode_counters();
    let html = format!(
        r#"<!DOCTYPE html><html><body style="margin:0">
          <img src="http://127.0.0.1:{port}/one.bmp" width="40" height="40">
        </body></html>"#
    );
    let options = ae_shell_headless::render::RenderOptions {
        viewport_width: 80.0,
        viewport_height: 80.0,
        // Subresources only load through a network loader, which the render
        // opens from the document URL.
        document_url: Some(format!("http://127.0.0.1:{port}/")),
        ..ae_shell_headless::render::RenderOptions::default()
    };
    let page = ae_shell_headless::render::render_html(&html, &options)?;
    let (ok_after, _) = ae_shell_headless::sandboxed_decode_counters();
    assert!(
        ok_after > ok_before,
        "the page's image must decode in the sandboxed decoder process"
    );
    // The decoded pixel really reached the rendered output.
    let shot = ae_codec::decode_png(&page.png)?;
    let idx = (usize::try_from(shot.width())? * 10 + 10) * 4;
    let px = &shot.rgba()[idx..idx + 4];
    assert!(
        px[0] > 0xB0 && px[1] < 0x60 && px[2] < 0x60,
        "expected the red image pixel in the render, got {px:?}"
    );

    // A payload the sandboxed decoder rejects costs exactly that image.
    let bad_html = format!(
        r#"<!DOCTYPE html><html><body style="margin:0">
          <p id="alive">still here</p>
          <img src="http://127.0.0.1:{port}/bad.bmp" width="40" height="40">
        </body></html>"#
    );
    let page = ae_shell_headless::render::render_html(&bad_html, &options)?;
    assert!(!page.png.is_empty(), "the page must still render");
    let (_, fail_after) = ae_shell_headless::sandboxed_decode_counters();
    assert!(
        fail_after > fail_before,
        "the rejected image must be counted against the sandboxed decoder"
    );

    // An SVG image is markup, not a codec bitstream: it must still appear,
    // both as an `<img>` and as a CSS background.
    let svg_html = format!(
        r#"<!DOCTYPE html><html><body style="margin:0">
          <img src="http://127.0.0.1:{port}/green.svg" width="40" height="40" style="display:block">
          <div style="width:40px;height:40px;background-image:url(http://127.0.0.1:{port}/blue.svg)"></div>
        </body></html>"#
    );
    let page = ae_shell_headless::render::render_html(&svg_html, &options)?;
    let shot = ae_codec::decode_png(&page.png)?;
    let pixel = |x: usize, y: usize| -> Result<[u8; 3], std::num::TryFromIntError> {
        let idx = (usize::try_from(shot.width())? * y + x) * 4;
        let px = &shot.rgba()[idx..idx + 3];
        Ok([px[0], px[1], px[2]])
    };
    assert_eq!(pixel(10, 10)?, [0, 255, 0], "SVG <img> must be painted");
    assert_eq!(
        pixel(10, 50)?,
        [0, 0, 255],
        "SVG background must be painted"
    );
    drop(server);
    Ok(())
}
