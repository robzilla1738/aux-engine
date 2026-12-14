//! System-font rendering for user-facing surfaces, with the deterministic
//! builtin faces kept as the conformance default.
//!
//! Spec: CSS Fonts 4 §5 (generic font families resolve to a UA-provided face)
//! and SPEC §1 (a headed browser renders like a browser).

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn render(system_fonts: bool) -> Result<(Vec<u8>, u32, u32), Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(320.0);
    options.viewport_height = 80.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = system_fonts;
    let page = render_html(
        "<!doctype html><html><body style=\"margin:8px;font-family:sans-serif;\
         font-size:24px\">The quick brown fox 0123</body></html>",
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    Ok((image.rgba().to_vec(), image.width(), image.height()))
}

fn ink(pixels: &[u8]) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[0] < 200 || pixel[1] < 200 || pixel[2] < 200)
        .count()
}

#[test]
fn system_fonts_paint_real_text() -> TestResult {
    let (pixels, width, height) = render(true)?;
    assert!(width > 0 && height > 0);
    let painted = ink(&pixels);
    assert!(painted > 100, "system-font text paints ink: {painted}");
    Ok(())
}

#[test]
fn builtin_faces_are_the_deterministic_default() -> TestResult {
    // Conformance renders compare pixels, so the default must produce
    // byte-identical output on repeated runs and never depend on host fonts.
    let first = render(false)?;
    let second = render(false)?;
    assert_eq!(first, second, "builtin rendering is reproducible");
    assert!(ink(&first.0) > 100, "builtin text still paints ink");
    Ok(())
}
