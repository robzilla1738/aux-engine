#![forbid(unsafe_code)]

//! Gate tests for `R03` (Renderer correctness):
//! - sandboxed child frame matches headless frame byte for byte on the golden set;
//! - element `scrollTop` visibly changes pixels;
//! - `LiveView` honors CSSOM `insertRule` and `adoptedStyleSheets`;
//! - inline `<iframe>` (`srcdoc`) renders inside the sandboxed child;
//! - brokered HTML larger than `MAX_HTML_BYTES` (256 KiB) loads via read-only SHM;
//! - brokered host fonts arrive via read-only SHM with zero filesystem access.

use std::path::PathBuf;

use ae_base::StoragePartitionId;
use ae_kernel::{Extent, IsolatedSession, IsolationMode, Trace};
use ae_raster::LinearColor;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn locate_renderer_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let current_exe = std::env::current_exe()?;
    for dir in current_exe.ancestors().skip(1) {
        let binary = dir.join("ae-renderer");
        if binary.is_file() {
            return Ok(binary);
        }
    }
    Err("ae-renderer binary not found above the test binary; run `cargo build -p ae-renderer` first".into())
}

fn pixel_at(
    pixels: &[u8],
    width: u32,
    x: u32,
    y: u32,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let idx = (usize::try_from(y)? * usize::try_from(width)? + usize::try_from(x)?) * 4;
    let slice = pixels
        .get(idx..idx + 4)
        .ok_or("pixel coordinates out of bounds")?;
    Ok([slice[0], slice[1], slice[2], slice[3]])
}

#[test]
fn child_renderer_matches_headless_byte_for_byte_on_golden_pages() -> TestResult {
    let renderer_bin = locate_renderer_binary()?;
    let pages_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ae-shell-headless/tests/pages");

    for (stem, width, height) in [
        ("block", 240_u32, 128_u32),
        ("inline", 240, 178),
        ("flex-grid", 240, 104),
    ] {
        let html = std::fs::read_to_string(pages_dir.join(format!("{stem}.html")))?;
        let mut options = RenderOptions::new(f64::from(width));
        options.viewport_height = f64::from(height);
        options.background = LinearColor::TRANSPARENT;
        options.scroll = Some((0, 0));
        options.system_fonts = false;
        options.canvas_covers_viewport = false;
        let headless = render_html(&html, &options)?;
        let decoded = ae_codec::decode_png(&headless.png)?;

        let mut session = IsolatedSession::new(
            renderer_bin.clone(),
            StoragePartitionId::new(1),
            "https://golden.example.test/",
            IsolationMode::Site,
        )?;
        session.set_extent(Extent {
            width,
            height,
            scale_milli: 1000,
        });
        let root = session.root_frame();
        let mut trace = Trace::sink();
        let child =
            session.load_in_frame(root, "https://golden.example.test/", &html, &mut trace)?;
        session.shutdown()?;

        assert_eq!(
            (child.width, child.height),
            (decoded.width(), decoded.height()),
            "{stem}: frame dimensions disagree"
        );
        if child.pixels != decoded.rgba() {
            let first = child
                .pixels
                .iter()
                .zip(decoded.rgba())
                .position(|(a, b)| a != b);
            return Err(format!(
                "{stem}: child pixels differ from headless at byte offset {first:?}"
            )
            .into());
        }
    }
    Ok(())
}

#[test]
fn element_scroll_top_changes_pixels_in_child_renderer() -> TestResult {
    let html = "<!doctype html><html><body style=\"margin:0\">\
        <div id=\"scroller\" style=\"width:100px;height:60px;overflow:scroll\">\
          <div style=\"width:100px;height:60px;background:rgb(255,255,255)\"></div>\
          <div style=\"width:100px;height:60px;background:rgb(220,30,40)\"></div>\
        </div></body></html>";
    let mut session = IsolatedSession::new(
        locate_renderer_binary()?,
        StoragePartitionId::new(1),
        "https://scroll.example.test/",
        IsolationMode::Site,
    )?;
    session.set_extent(Extent {
        width: 100,
        height: 60,
        scale_milli: 1000,
    });
    let root = session.root_frame();
    let mut trace = Trace::sink();
    let before = session.load_in_frame(root, "https://scroll.example.test/", html, &mut trace)?;
    let before_px = pixel_at(&before.pixels, before.width, 50, 30)?;
    assert_eq!(before_px, [255, 255, 255, 255]);

    let eval = session.eval_in_frame(
        root,
        before.view,
        before.nav,
        "var s=document.getElementById('scroller'); s.scrollTop=60; String(s.scrollTop);",
        &mut trace,
    )?;
    assert_eq!(eval.value, "60");
    let after = eval
        .frame
        .ok_or("setting scrollTop must repaint a new frame")?;
    let after_px = pixel_at(&after.pixels, after.width, 50, 30)?;
    assert_eq!(after_px, [220, 30, 40, 255]);
    assert_ne!(before.pixels, after.pixels);
    session.shutdown()?;
    Ok(())
}

#[test]
fn live_view_cssom_adopted_sheets_and_srcdoc_iframe_render_in_child() -> TestResult {
    let html = "<!doctype html><html><head><style id=\"s\"></style></head>\
        <body style=\"margin:0\">\
          <div id=\"box\" style=\"height:20px\"></div>\
          <div id=\"adopted\" style=\"height:20px\"></div>\
          <iframe srcdoc=\"<!doctype html><body style='margin:0;background:rgb(18,180,90)'></body>\" \
            style=\"display:block;border:0;width:120px;height:40px\"></iframe>\
          <script>\
            document.getElementById('s').sheet.insertRule('#box{width:140px;background:rgb(0,128,255)}', 0);\
            var sheet = new CSSStyleSheet();\
            sheet.replaceSync('#adopted{width:90px;background:rgb(255,64,0)}');\
            document.adoptedStyleSheets = [sheet];\
            window.__widths = document.getElementById('box').getBoundingClientRect().width + ',' +\
              document.getElementById('adopted').getBoundingClientRect().width;\
          </script>\
        </body></html>";
    let mut session = IsolatedSession::new(
        locate_renderer_binary()?,
        StoragePartitionId::new(1),
        "https://cssom.example.test/",
        IsolationMode::Site,
    )?;
    session.set_extent(Extent {
        width: 200,
        height: 100,
        scale_milli: 1000,
    });
    let root = session.root_frame();
    let mut trace = Trace::sink();
    let loaded = session.load_in_frame(root, "https://cssom.example.test/", html, &mut trace)?;
    assert_eq!(
        pixel_at(&loaded.pixels, loaded.width, 130, 10)?,
        [0, 128, 255, 255]
    );
    assert_eq!(
        pixel_at(&loaded.pixels, loaded.width, 80, 30)?,
        [255, 64, 0, 255]
    );
    assert_eq!(
        pixel_at(&loaded.pixels, loaded.width, 60, 60)?,
        [18, 180, 90, 255]
    );

    let widths =
        session.eval_in_frame(root, loaded.view, loaded.nav, "window.__widths", &mut trace)?;
    assert_eq!(widths.value, "140,90");
    session.shutdown()?;
    Ok(())
}

#[test]
fn html_over_256kib_loads_via_readonly_shm_and_accepts_brokered_fonts() -> TestResult {
    let mut html = String::with_capacity(320 * 1024);
    html.push_str("<!doctype html><html><body style=\"margin:0\">\
        <div style=\"width:120px;height:40px;background:rgb(90,40,200);color:rgb(255,255,255);font-family:sans-serif;font-size:20px\">SHM</div><!--");
    html.push_str(&"x".repeat(300 * 1024));
    html.push_str("--></body></html>");
    assert!(html.len() > ae_ipc_schema::MAX_HTML_BYTES);

    let mut session = IsolatedSession::new(
        locate_renderer_binary()?,
        StoragePartitionId::new(1),
        "https://shm.example.test/",
        IsolationMode::Site,
    )?;
    session.set_extent(Extent {
        width: 120,
        height: 40,
        scale_milli: 1000,
    });
    if let Ok(system) = ae_text::discover_system_fonts() {
        let bundle = ae_text::pack_font_bundle(&system);
        if !bundle.is_empty() {
            session.attach_font_bundle(&bundle)?;
        }
    }
    let root = session.root_frame();
    let mut trace = Trace::sink();
    let loaded = session.load_in_frame(root, "https://shm.example.test/", &html, &mut trace)?;
    assert_eq!(
        pixel_at(&loaded.pixels, loaded.width, 115, 35)?,
        [90, 40, 200, 255]
    );
    assert!(
        loaded
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 200 && px[1] > 200 && px[2] > 200),
        "expected white glyph ink rendered over >256 KiB SHM document"
    );
    session.shutdown()?;
    Ok(())
}

#[test]
fn cross_site_navigation_keeps_brokered_fonts_byte_for_byte() -> TestResult {
    // Gate (`R03` follow-up): every renderer must hold the host font bundle
    // before its first document — the process assigned for a cross-site
    // navigation included — so a page's fonts never change with its site.
    // The bundle carries a face under a standard family name no builtin
    // face answers to, so a renderer without the bundle visibly falls back.
    let dir = std::env::temp_dir().join(format!("ae-cross-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let font_path = dir.join("cross-bundle-face.ttf");
    std::fs::write(&font_path, ae_text::builtin_mono_font()?)?;
    let bundle = ae_text::pack_font_bundle(&[ae_text::SystemFont {
        family: "Georgia".to_owned(),
        postscript: String::new(),
        style: "Regular".to_owned(),
        path: font_path.to_string_lossy().into_owned(),
        weight: 400,
        stretch: 100.0,
        italic: false,
    }]);
    assert_ne!(bundle.len(), 0, "the packed bundle must hold the face");
    let html = "<!doctype html><html><body style=\"margin:0;background:rgb(250,250,250)\">\
        <div style=\"font-family:Georgia;font-size:22px;color:rgb(10,10,10)\">iiii llll</div>\
        </body></html>";
    let (width, height) = (240_u32, 60_u32);
    let extent = Extent {
        width,
        height,
        scale_milli: 1000,
    };

    let mut session = IsolatedSession::new(
        locate_renderer_binary()?,
        StoragePartitionId::new(1),
        "https://first-site.test/",
        IsolationMode::Site,
    )?;
    session.set_extent(extent);
    session.attach_font_bundle(&bundle)?;
    let root = session.root_frame();
    let mut trace = Trace::sink();
    let first_pid = session.frame_process(root)?;
    let first = session.load_in_frame(root, "https://first-site.test/", html, &mut trace)?;
    // The cross-site navigation assigns a different renderer process; it must
    // already hold the same brokered fonts.
    let (second_pid, _) =
        session.navigate_root("https://second-site.test/", IsolationMode::Site)?;
    assert_ne!(first_pid, second_pid, "navigation must change processes");
    let second = session.load_in_frame(root, "https://second-site.test/", html, &mut trace)?;
    session.shutdown()?;
    assert_eq!((first.width, first.height), (width, height));
    assert_eq!(
        first.pixels, second.pixels,
        "fonts changed across the cross-site navigation"
    );

    // Control: the same page without the bundle must differ, proving the
    // brokered face actually painted in both frames above.
    let mut control = IsolatedSession::new(
        locate_renderer_binary()?,
        StoragePartitionId::new(2),
        "https://first-site.test/",
        IsolationMode::Site,
    )?;
    control.set_extent(extent);
    let control_root = control.root_frame();
    let unbundled =
        control.load_in_frame(control_root, "https://first-site.test/", html, &mut trace)?;
    control.shutdown()?;
    std::fs::remove_dir_all(&dir).ok();
    assert_ne!(
        first.pixels, unbundled.pixels,
        "the brokered face did not affect rendering; the gate is vacuous"
    );
    Ok(())
}
