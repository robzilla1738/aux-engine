//! Deeply nested blurred groups under 3D lower within the filter budget even
//! when the viewport is very wide or tall.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn nested_html(width: u32, height: u32, count: usize) -> String {
    let div = format!(
        "<div style=\"filter:blur(1px);transform:perspective(500px) rotateY(1deg);\
         width:{width}px;height:{height}px;background:rgba(0,0,255,.1)\">"
    );
    format!(
        "<!doctype html><body style=\"margin:0\">{}x{}",
        div.repeat(count),
        "</div>".repeat(count)
    )
}

#[test]
fn wide_nested_3d_blur_groups_fall_back_instead_of_failing() -> TestResult {
    let mut options = RenderOptions::new(6000.0);
    options.viewport_height = 400.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    let page = render_html(&nested_html(6000, 400, 48), &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = ae_codec::decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (6000, 400));
    assert!(
        image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&pixel| pixel != [255; 4]),
        "the nested blurred content must still paint"
    );
    Ok(())
}
