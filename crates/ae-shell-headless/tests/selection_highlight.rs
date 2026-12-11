//! Selection highlight matches the system colors the reference paints with CSS.
//!
//! `getSelection().addRange` stores a range. Paint covers that range with
//! `Highlight` and draws its glyphs in `HighlightText`. The pixels match the
//! reference span that sets those same system colors.

use std::path::{Path, PathBuf};

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn corpus_file(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../corpora/wpt")
        .join(relative)
}

struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    fn decode(png: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        let image = ae_codec::decode_png(png)?;
        Ok(Self {
            width: image.width(),
            height: image.height(),
            rgba: image.rgba().to_vec(),
        })
    }

    fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let width = usize::try_from(self.width).ok()?;
        let height = usize::try_from(self.height).ok()?;
        let column = usize::try_from(x).ok()?;
        let row = usize::try_from(y).ok()?;
        if column >= width || row >= height {
            return None;
        }
        let offset = row
            .checked_mul(width)?
            .checked_add(column)?
            .checked_mul(4)?;
        let bytes = self.rgba.get(offset..offset.checked_add(4)?)?;
        Some([
            *bytes.first()?,
            *bytes.get(1)?,
            *bytes.get(2)?,
            *bytes.get(3)?,
        ])
    }
}

fn options_for(path: &Path) -> Result<RenderOptions, Box<dyn std::error::Error>> {
    let dir = path
        .parent()
        .ok_or("html path has no directory")?
        .to_path_buf();
    let mut options = RenderOptions::with_resource_dirs(800.0, Some(dir), None);
    options.viewport_height = 600.0;
    options.canvas_covers_viewport = true;
    Ok(options)
}

fn render_file(path: &Path) -> Result<Image, Box<dyn std::error::Error>> {
    let html = std::fs::read_to_string(path)?;
    let page = render_html(&html, &options_for(path)?)?;
    if page.diagnostics.script_errors != 0 {
        return Err(format!(
            "{} ran with {} script error(s)",
            path.display(),
            page.diagnostics.script_errors
        )
        .into());
    }
    Image::decode(&page.png)
}

#[test]
fn selected_text_matches_highlight_reference() -> TestResult {
    let test_path = corpus_file("css/css-color/system-color-hightlights-vs-getSelection-001.html");
    let reference_path = corpus_file(
        "css/css-color/reference/system-color-hightlights-vs-getSelection-001-ref.html",
    );
    let test = render_file(&test_path)?;
    let reference = render_file(&reference_path)?;
    if test.width != reference.width || test.height != reference.height {
        return Err(format!(
            "canvas {}x{} != reference {}x{}",
            test.width, test.height, reference.width, reference.height
        )
        .into());
    }
    for y in 0..test.height {
        for x in 0..test.width {
            let actual = test.pixel(x, y).ok_or("test pixel missing")?;
            let expected = reference.pixel(x, y).ok_or("reference pixel missing")?;
            if actual != expected {
                return Err(
                    format!("pixel ({x}, {y}) is {actual:?}, reference is {expected:?}").into(),
                );
            }
        }
    }
    Ok(())
}
