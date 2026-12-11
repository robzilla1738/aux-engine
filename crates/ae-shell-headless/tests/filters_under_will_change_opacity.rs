//! `filters-under-will-change-opacity` paints the scripted opacity.
//!
//! The reftest starts at `opacity: 1`, waits two animation frames, then sets
//! `opacity: 0.5` and drops `reftest-wait`. It declares no fuzzy metadata, so
//! a pixel inside the filtered box must equal the same pixel of the match
//! reference.

use std::path::{Path, PathBuf};

use ae_codec::Image;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// WPT corpus next to the engine checkout, same relative root the font-face
/// test in `render.rs` uses.
fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../corpora/wpt")
}

#[test]
fn filtered_box_matches_the_reference_pixel() -> TestResult {
    let server_root = corpus_root();
    let test_path = server_root.join("css/css-color/filters-under-will-change-opacity.html");
    let test_html = std::fs::read_to_string(&test_path)?;
    let href = match_href(&test_html)?;
    let Some(document_dir) = test_path.parent().map(Path::to_path_buf) else {
        return Err("the reftest has no parent directory".into());
    };
    let reference_path = document_dir.join(href);
    let reference_html = std::fs::read_to_string(&reference_path)?;
    let mut options =
        RenderOptions::with_resource_dirs(800.0, Some(document_dir), Some(server_root));
    options.viewport_height = 600.0;
    options.canvas_covers_viewport = true;

    let rendered = render_html(&test_html, &options)?;
    let reference = render_html(&reference_html, &options)?;
    if rendered.diagnostics.scripts_executed != 3 || rendered.diagnostics.script_errors != 0 {
        return Err(format!(
            "classic scripts executed {}, errors {}",
            rendered.diagnostics.scripts_executed, rendered.diagnostics.script_errors
        )
        .into());
    }
    let rendered_image = ae_codec::decode_png(&rendered.png)?;
    let reference_image = ae_codec::decode_png(&reference.png)?;
    let (x, y) = filtered_box_pixel(&reference_image)?;
    let actual = rgba_at(&rendered_image, x, y)?;
    let expected = rgba_at(&reference_image, x, y)?;
    if actual != expected {
        return Err(format!("pixel {x},{y} is {actual:?}, reference is {expected:?}").into());
    }
    Ok(())
}

/// `href` of the first `<link rel="match">`.
fn match_href(html: &str) -> Result<&str, String> {
    let Some(start) = html.find("rel=\"match\"") else {
        return Err("test has no match link".to_owned());
    };
    let Some(after) = html.get(start..) else {
        return Err("match link is truncated".to_owned());
    };
    let Some(href_at) = after.find("href=\"") else {
        return Err("match link has no href".to_owned());
    };
    let Some(rest) = after.get(href_at + "href=\"".len()..) else {
        return Err("href is truncated".to_owned());
    };
    let Some(end) = rest.find('"') else {
        return Err("href is unterminated".to_owned());
    };
    let Some(href) = rest.get(..end).filter(|href| !href.is_empty()) else {
        return Err("href is empty".to_owned());
    };
    Ok(href)
}

/// A pixel inside the reference's filtered box, below the first blue sample.
fn filtered_box_pixel(image: &Image) -> Result<(u32, u32), String> {
    let mut y = 0;
    while y < image.height() {
        let mut x = 0;
        while x < image.width() {
            let pixel = rgba_at(image, x, y)?;
            if pixel[2] == 255 && pixel[2] > pixel[0] {
                let inside = y.saturating_add(8);
                let y = if inside < image.height() { inside } else { y };
                return Ok((x, y));
            }
            x = x.saturating_add(1);
        }
        y = y.saturating_add(1);
    }
    Err("reference has no filtered-box pixel".to_owned())
}

fn rgba_at(image: &Image, x: u32, y: u32) -> Result<[u8; 4], String> {
    if x >= image.width() || y >= image.height() {
        return Err(format!(
            "pixel {x},{y} is outside {}x{}",
            image.width(),
            image.height()
        ));
    }
    let width = usize::try_from(image.width()).map_err(|_| "width does not fit".to_owned())?;
    let column = usize::try_from(x).map_err(|_| "x does not fit".to_owned())?;
    let row = usize::try_from(y).map_err(|_| "y does not fit".to_owned())?;
    let index = row
        .checked_mul(width)
        .and_then(|start| start.checked_add(column))
        .and_then(|offset| offset.checked_mul(4))
        .ok_or_else(|| "pixel offset overflow".to_owned())?;
    let end = index
        .checked_add(4)
        .ok_or_else(|| "pixel offset overflow".to_owned())?;
    let bytes = image
        .rgba()
        .get(index..end)
        .ok_or_else(|| "pixel bytes are missing".to_owned())?;
    let pixel: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "pixel bytes are short".to_owned())?;
    Ok(pixel)
}
