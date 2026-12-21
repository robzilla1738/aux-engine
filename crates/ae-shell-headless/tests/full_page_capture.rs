//! Default full-page capture covers the document's scrollable overflow region,
//! while an explicit viewport height (rendered through `RenderOptions::scroll`)
//! stays viewport-clipped.
//!
//! Spec: CSS Overflow 3 §2.2 & CSSOM View §6 (`scrollHeight`).

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

const FIXTURE: &str = include_str!("pages/full-page-viewport-overflow.html");

#[test]
fn default_full_page_canvas_uses_scrollable_overflow_height()
-> Result<(), Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(320.0);
    options.viewport_height = 300.0;
    let page = render_html(FIXTURE, &options)?;
    assert!(
        (page.layout_root.height - 300.0).abs() < 0.5,
        "fixture root must stay viewport-tall, got {}",
        page.layout_root.height
    );
    assert_eq!(page.width, 320);
    assert_eq!(
        page.height, 1200,
        "full-page capture must cover overflowing content"
    );
    let image = decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (320, 1200));
    let start = (1100 * 320 + 10) * 4;
    let pixel = image
        .rgba()
        .get(start..start + 4)
        .ok_or("bottom pixel missing")?;
    assert!(
        pixel[1] > 150 && pixel[0] < 80 && pixel[2] < 80,
        "content below the viewport must be captured, got {pixel:?}"
    );
    Ok(())
}

#[test]
fn explicit_viewport_height_remains_viewport_clipped() -> Result<(), Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(320.0);
    options.viewport_height = 300.0;
    options.scroll = Some((0, 0));
    let page = render_html(FIXTURE, &options)?;
    assert_eq!((page.width, page.height), (320, 300));
    let image = decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (320, 300));
    Ok(())
}
