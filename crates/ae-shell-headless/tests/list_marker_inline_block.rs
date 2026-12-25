//! CSS Lists 3 §3.1, CSS 2.2 §12.5.1: an outside marker aligns with the first
//! in-flow line even when a split inline wraps that line.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn list_marker_aligns_with_the_first_line_inside_a_split_inline() -> TestResult {
    let html = r#"<!doctype html><body style="margin:0;background:white">
        <style>
          ul, li { margin: 0; padding: 0; }
          ul { padding-left: 40px; list-style-type: disc; }
          li { color: red; }
        </style>
        <ul><li>
          <div style="display:inline">x<span style="display:inline"><div style="display:block;height:20px"></div></span></div>
          <div>y</div>
        </li></ul>"#;
    let mut options = RenderOptions::new(160.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    let page = render_html(html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = ae_codec::decode_png(&page.png)?;
    let rgba = image.rgba();
    let mut marker_rows = Vec::new();
    let mut text_rows = Vec::new();
    for y in 0..image.height() {
        for x in 0..image.width() {
            let at = ((y * image.width() + x) * 4) as usize;
            let [r, g, b, a] = rgba[at..at + 4] else {
                continue;
            };
            if a > 0 && r > 180 && g < 100 && b < 100 {
                if x < 35 {
                    marker_rows.push(y);
                } else if x >= 40 {
                    text_rows.push(y);
                }
            }
        }
    }
    let marker_center = f64::from(
        marker_rows.iter().min().copied().unwrap_or(0)
            + marker_rows.iter().max().copied().unwrap_or(0),
    ) / 2.0;
    let first_line_top = f64::from(text_rows.iter().min().copied().unwrap_or(0));
    assert!(!marker_rows.is_empty(), "marker ink missing");
    assert!(
        (marker_center - first_line_top).abs() <= 16.0,
        "marker center {marker_center} is not on the first text line at {first_line_top}"
    );
    Ok(())
}
