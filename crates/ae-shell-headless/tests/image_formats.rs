//! The renderer decodes PNG, JPEG, GIF, and WebP image resources end to end.
//!
//! The codec has its own byte-level tests; this lane proves the page loader
//! reaches it for `<img>` sources and that painted pixels are the decoded
//! colors, with the fixture files from `ae-codec/tests/fixtures`.

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Raster {
    width: u32,
    pixels: Vec<u8>,
}

impl Raster {
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = usize::try_from(y).unwrap_or(0) * usize::try_from(self.width).unwrap_or(0)
            + usize::try_from(x).unwrap_or(0);
        let start = index.saturating_mul(4);
        let chunk = self
            .pixels
            .get(start..start.saturating_add(4))
            .unwrap_or(&[0, 0, 0, 0]);
        [chunk[0], chunk[1], chunk[2], chunk[3]]
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ae-codec/tests/fixtures")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("../ae-codec/tests/fixtures"))
}

fn render(markup: &str) -> Result<Raster, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(120.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    options.document_dir = Some(fixtures());
    let page = render_html(&format!("<!doctype html>{markup}"), &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    Ok(Raster {
        width: image.width(),
        pixels: image.rgba().to_vec(),
    })
}

fn close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual[..3]
        .iter()
        .zip(expected[..3].iter())
        .all(|(a, b)| a.abs_diff(*b) <= tolerance)
}

#[test]
fn image_dimension_attributes_are_presentational_hints() -> TestResult {
    // `width`/`height` attributes size the image (WHATWG HTML §15.5.1.1)...
    let hinted = render(
        "<body style=\"margin:0\"><img src=\"tiny.png\" width=\"80\" height=\"40\"></body>",
    )?;
    assert_eq!(hinted.pixel(10, 10), [17, 34, 51, 255]);
    assert_eq!(hinted.pixel(10, 39), [17, 34, 51, 255]);

    // ...and an author declaration wins over the hint (CSS Cascade 5 §6.4.4).
    let overridden = render(
        "<body style=\"margin:0\"><img src=\"tiny.png\" width=\"80\" height=\"80\" \
         style=\"width:40px;height:20px\"></body>",
    )?;
    assert_eq!(overridden.pixel(10, 10), [17, 34, 51, 255]);
    assert_eq!(
        overridden.pixel(10, 30),
        [255, 255, 255, 255],
        "the author height, not the attribute, sets the painted box"
    );
    Ok(())
}

#[test]
fn jpeg_gif_and_webp_images_paint_their_decoded_pixels() -> TestResult {
    // JPEG: the 8x8 fixture is a solid sRGB (200,100,50). Scaled to 80x80.
    let jpeg = render(
        "<body style=\"margin:0\"><img src=\"baseline.jpg\" width=\"80\" height=\"80\"></body>",
    )?;
    assert!(
        close(jpeg.pixel(40, 40), [200, 100, 50, 255], 4),
        "jpeg center {:?}",
        jpeg.pixel(40, 40)
    );

    // GIF: the 8x8 fixture is red/green/blue with a transparent column. The
    // scaled image keeps those colors at the matching quadrants.
    let gif = render(
        "<body style=\"margin:0\"><img src=\"transparent.gif\" width=\"80\" height=\"80\"></body>",
    )?;
    // Source pixel (sx, sy) maps to the center of its 10x10 cell after the
    // 8x8 image is scaled into the 80x80 box.
    let cell = |sx: u32, sy: u32| gif.pixel(sx * 10 + 5, sy * 10 + 5);
    let red = cell(0, 0);
    assert!(
        red[0] > 200 && red[1] < 60 && red[2] < 60,
        "gif red pixel {red:?}"
    );
    let green = cell(0, 1);
    assert!(green[1] > 90 && green[0] < 60, "gif green pixel {green:?}");
    let blue = cell(4, 1);
    assert!(
        blue[2] > 200 && blue[0] < 60 && blue[1] < 60,
        "gif blue pixel {blue:?}"
    );
    let transparent = cell(4, 0);
    assert_eq!(
        transparent,
        [255, 255, 255, 255],
        "the transparent palette index shows the page background"
    );

    // WebP (lossless): the 8x8 fixture is the same solid sRGB (200,100,50).
    let webp = render(
        "<body style=\"margin:0\"><img src=\"lossless.webp\" width=\"80\" height=\"80\"></body>",
    )?;
    assert!(
        close(webp.pixel(40, 40), [200, 100, 50, 255], 2),
        "webp center {:?}",
        webp.pixel(40, 40)
    );

    // PNG stays on the same path.
    let png = render(
        "<body style=\"margin:0\"><img src=\"tiny.png\" width=\"80\" height=\"80\"></body>",
    )?;
    assert_eq!(png.pixel(40, 40), [17, 34, 51, 255]);
    Ok(())
}
