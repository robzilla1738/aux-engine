//! CSS Transforms 2 §4: a 3D rendering context follows DOM children even
//! through inline boxes and implied table row groups.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn render(html: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(120.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    let page = render_html(html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    Ok(page.png)
}

#[test]
fn block_inside_inline_is_flattened_by_the_inline_parent() -> TestResult {
    let html = r#"<!doctype html><body style="margin:0;background:white">
        <div style="display:block;width:100px;height:100px;transform-style:preserve-3d;transform:rotateX(90deg)">
          <div style="display:inline">
            <div style="display:block;width:100px;height:100px;transform:rotateX(-90deg);background:red"></div>
          </div>
        </div>"#;
    let blank = "<!doctype html><body style=\"margin:0;background:white\">";
    assert_eq!(render(html)?, render(blank)?);
    Ok(())
}

#[test]
fn perspective_does_not_cross_a_plain_inline_parent() -> TestResult {
    let html = r#"<!doctype html><body style="margin:0;background:white">
        <div style="width:100px;height:100px;background:red;perspective:100px">
          <div style="display:inline">
            <div style="width:100px;height:100px;transform:translateZ(-100px);background:green"></div>
          </div>
        </div>"#;
    let green = r#"<!doctype html><body style="margin:0;background:white">
        <div style="width:100px;height:100px;background:green"></div>"#;
    assert_eq!(render(html)?, render(green)?);
    Ok(())
}

#[test]
fn implied_tbody_remains_a_flat_rendering_context_boundary() -> TestResult {
    let html = r#"<!doctype html><body style="margin:0;background:white">
        <style>
          body > div { transform: rotateX(90deg); transform-style: preserve-3d; }
          table, tr, td { transform-style: preserve-3d; }
          td > div { width: 100px; height: 100px; transform: rotateX(90deg); background: red; }
        </style>
        <div>
          <table><tr><td><div></div></td></tr></table>
        </div>"#;
    let blank = "<!doctype html><body style=\"margin:0;background:white\">";
    assert_eq!(render(html)?, render(blank)?);
    Ok(())
}
