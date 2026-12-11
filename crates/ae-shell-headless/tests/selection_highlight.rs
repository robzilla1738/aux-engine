//! Selection highlight matches the system colors the reference paints with CSS.
//!
//! `getSelection().addRange` stores a range. Paint covers that range with
//! `Highlight` and draws its glyphs in `HighlightText`, both from
//! [`ae_css::color::lookup_system_color`].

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

fn system_rgba(name: &str) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let rgba = ae_css::color::lookup_system_color(name)
        .ok_or_else(|| format!("system color {name} is not defined"))?;
    let linear = ae_raster::Color::srgb(rgba.r, rgba.g, rgba.b, rgba.a)
        .map_err(|error| error.to_string())?
        .to_linear_srgb();
    Ok(linear.to_rgba8_srgb())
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
    let highlight = system_rgba("highlight")?;
    let highlight_text = system_rgba("highlighttext")?;
    let test_path = corpus_file("css/css-color/system-color-hightlights-vs-getSelection-001.html");
    let reference_path = corpus_file(
        "css/css-color/reference/system-color-hightlights-vs-getSelection-001-ref.html",
    );
    let test = render_file(&test_path)?;
    let reference = render_file(&reference_path)?;
    if test.width != reference.width {
        return Err(format!(
            "canvas width {} != reference {}",
            test.width, reference.width
        )
        .into());
    }

    let mut rows = Vec::new();
    for y in 0..test.height {
        let mut hit = false;
        for x in 0..test.width {
            if test.pixel(x, y) == Some(highlight) {
                hit = true;
                break;
            }
        }
        if hit {
            rows.push(y);
        }
    }
    let row_count = rows.len();
    if row_count < 8 {
        return Err(format!(
            "selection highlight covered {row_count} rows in {}x{}",
            test.width, test.height
        )
        .into());
    }
    let half = usize::try_from(test.height / 2).map_err(|_| "canvas height does not fit usize")?;
    if row_count >= half {
        return Err(format!(
            "selection highlight covers {row_count} rows of {}; unselected text was highlighted",
            test.height
        )
        .into());
    }
    let band_top = *rows.first().ok_or("highlight rows vanished")?;
    // The rect edge is antialiased. Leave those rows out of the unselected check.
    let unselected_end = band_top.saturating_sub(2);
    if unselected_end == 0 {
        return Err("selection highlight reaches the top of the canvas".into());
    }
    for y in 0..unselected_end {
        for x in 0..test.width {
            let actual = test.pixel(x, y).ok_or("test pixel above the selection")?;
            if actual == highlight {
                return Err(format!("unselected pixel at ({x}, {y}) is Highlight").into());
            }
            let expected = reference
                .pixel(x, y)
                .ok_or("reference is shorter than the unselected region")?;
            if actual != expected {
                return Err(format!(
                    "unselected pixel at ({x}, {y}) is {actual:?}, reference is {expected:?}"
                )
                .into());
            }
        }
    }

    let mut text_pixel = None;
    for &y in &rows {
        for x in 0..test.width {
            if test.pixel(x, y) == Some(highlight_text) {
                text_pixel = Some((x, y));
                break;
            }
        }
        if text_pixel.is_some() {
            break;
        }
    }
    let Some((x, y)) = text_pixel else {
        return Err("selected text has no HighlightText pixel inside the highlight".into());
    };
    let actual = test.pixel(x, y).ok_or("selected text pixel missing")?;
    let expected = reference.pixel(x, y).ok_or_else(|| {
        format!("reference has no pixel at the selected text coordinate ({x}, {y})")
    })?;
    if actual != expected {
        return Err(format!(
            "selected text at ({x}, {y}) is {actual:?}, reference is {expected:?}"
        )
        .into());
    }
    Ok(())
}
