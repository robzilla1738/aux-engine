//! The UA focus ring follows the focus modality.
//!
//! Spec: CSS UI 4 §3.3 (the default focus indicator is UA-defined) and
//! Selectors 4 §8.2 (`:focus-visible` follows the input modality).

use ae_codec::decode_png;
use ae_dom::Document;
use ae_shell_headless::render::{RenderOptions, render_html, render_live_document};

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

    fn count(&self, rect: (u32, u32, u32, u32), color: [u8; 4]) -> usize {
        let (left, top, width, height) = rect;
        let mut total = 0;
        for y in top..top + height {
            for x in left..left + width {
                if self.pixel(x, y) == color {
                    total += 1;
                }
            }
        }
        total
    }
}

fn raster(image: &ae_raster::Image) -> Raster {
    Raster {
        width: image.width,
        pixels: image.pixels.clone(),
    }
}

fn raster_decoded(image: &ae_codec::Image) -> Raster {
    Raster {
        width: image.width(),
        pixels: image.rgba().to_vec(),
    }
}

fn render_html_page(html: &str) -> Result<Raster, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(200.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    let page = render_html(html, &options)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    Ok(raster_decoded(&decode_png(&page.png)?))
}

const BUTTON: &str = "<button id=b style=\"display:block;margin:20px;width:120px;height:40px;\
                      background:#dddddd\">focus</button>";

#[test]
fn script_focus_paints_no_ua_ring() -> TestResult {
    // `element.focus()` from script is not a keyboard interaction, so the UA
    // `:focus-visible` ring stays off (the css-shadow reftest depends on this).
    let page = render_html_page(&format!(
        "<!doctype html><html><body style=\"margin:0\">{BUTTON}\
         <script>document.getElementById('b').focus();</script></body></html>"
    ))?;
    assert_eq!(
        page.count((140, 18, 8, 44), [26, 115, 232, 255]),
        0,
        "script focus does not match :focus-visible"
    );
    Ok(())
}

#[test]
fn keyboard_focus_paints_the_ua_ring() -> TestResult {
    let mut document = Document::new()?;
    document.set_document_html(&format!(
        "<!doctype html><html><body style=\"margin:0\">{BUTTON}</body></html>"
    ))?;
    let button = document
        .get_element_by_id("b")?
        .ok_or("button is missing")?;
    document.focus_element(button)?;
    document.set_focus_visible(true);
    let mut options = RenderOptions::new(200.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    let image = render_live_document(&document, &options)?;
    let page = raster(&image);
    // The button border box is x 20..140, y 20..60; the 2px ring sits outside.
    let ring = page.count((140, 18, 8, 44), [26, 115, 232, 255]);
    assert!(ring > 40, "keyboard focus paints the ring: {ring}");
    Ok(())
}

#[test]
fn author_outline_overrides_the_ua_ring() -> TestResult {
    let page = render_html_page(&format!(
        "<!doctype html><html><head><style>#b:focus {{ outline: 4px solid #ff0000 }}\
         </style></head><body style=\"margin:0\">{BUTTON}\
         <script>document.getElementById('b').focus();</script></body></html>"
    ))?;
    let red = page.count((140, 18, 8, 44), [255, 0, 0, 255]);
    assert!(red > 80, "the author outline is what paints: {red}");
    assert_eq!(
        page.count((140, 18, 8, 44), [26, 115, 232, 255]),
        0,
        "the UA ring does not paint through an author override"
    );
    Ok(())
}
