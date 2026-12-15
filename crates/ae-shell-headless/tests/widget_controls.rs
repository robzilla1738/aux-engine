//! Widget form controls: checkboxes, radios, color swatches, ranges, and
//! button-like inputs generate boxes and paint their state.
//!
//! Spec: WHATWG HTML §4.10.5 (input types), §15.5.1 (the rendering section's
//! UA-default control sizes and decorations), CSS UI 4 §3.1 (border-box).

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Raster {
    width: u32,
    pixels: Vec<u8>,
}

impl Raster {
    fn pixel(&self, left: u32, top: u32) -> [u8; 4] {
        let index = usize::try_from(top).unwrap_or(0) * usize::try_from(self.width).unwrap_or(0)
            + usize::try_from(left).unwrap_or(0);
        let start = index.saturating_mul(4);
        let chunk = self
            .pixels
            .get(start..start.saturating_add(4))
            .unwrap_or(&[0, 0, 0, 0]);
        [chunk[0], chunk[1], chunk[2], chunk[3]]
    }

    /// Counts non-white pixels inside `(left, top, span_x, span_y)`.
    fn dark_pixels(&self, left: u32, top: u32, span_x: u32, span_y: u32) -> usize {
        let mut count = 0;
        for row in top..top.saturating_add(span_y) {
            for column in left..left.saturating_add(span_x) {
                let [red, green, blue, alpha] = self.pixel(column, row);
                if alpha > 0 && (red < 200 || green < 200 || blue < 200) {
                    count += 1;
                }
            }
        }
        count
    }
}

fn raster(body: &str) -> Result<Raster, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(200.0);
    options.viewport_height = 120.0;
    options.canvas_covers_viewport = true;
    let page = render_html(
        &format!(
            "<!doctype html><html><body style=\"margin:0;background:#fff\">{body}</body></html>"
        ),
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = decode_png(&page.png)?;
    Ok(Raster {
        width: image.width(),
        pixels: image.rgba().to_vec(),
    })
}

#[test]
fn checkbox_paints_its_box_and_checked_fill() -> TestResult {
    let unchecked = raster("<input type=checkbox id=c>")?;
    let checked = raster("<input type=checkbox id=c checked>")?;
    // The widget is 13x13 at the origin with a UA border and field background.
    assert!(
        unchecked.dark_pixels(0, 0, 13, 13) > 0,
        "an unchecked checkbox still paints its border"
    );
    // The checked state fills the field; unchecked keeps it light.
    assert!(
        checked.dark_pixels(2, 2, 9, 9) > unchecked.dark_pixels(2, 2, 9, 9),
        "checked fill adds dark pixels"
    );
    assert!(
        checked.dark_pixels(0, 0, 13, 13) > 100,
        "the checked widget is mostly filled"
    );
    Ok(())
}

#[test]
fn radio_paints_a_checked_fill() -> TestResult {
    let unchecked = raster("<input type=radio name=g>")?;
    let checked = raster("<input type=radio name=g checked>")?;
    assert!(checked.dark_pixels(2, 2, 9, 9) > unchecked.dark_pixels(2, 2, 9, 9));
    Ok(())
}

#[test]
fn color_input_paints_its_swatch() -> TestResult {
    let red = raster("<input type=color value=\"#ff0000\">")?;
    let green = raster("<input type=color value=\"#00ff00\">")?;
    let [red_r, red_g, red_b, _] = red.pixel(4, 4);
    assert!(
        red_r > 200 && red_g < 80 && red_b < 80,
        "red swatch, got {red_r},{red_g},{red_b}"
    );
    let [green_r, green_g, green_b, _] = green.pixel(4, 4);
    assert!(
        green_g > 200 && green_r < 80 && green_b < 80,
        "green swatch, got {green_r},{green_g},{green_b}"
    );
    Ok(())
}

#[test]
fn range_paints_its_track() -> TestResult {
    let range = raster("<input type=range min=0 max=100 value=0>")?;
    // The control keeps its 129x21 UA box: a 1px border around a gray track.
    assert!(
        range.dark_pixels(0, 0, 129, 21) > 200,
        "the track and border paint"
    );
    let [red, green, blue, _] = range.pixel(64, 10);
    assert!(
        red == green && green == blue && red > 150,
        "the interior is the neutral track color, got {red},{green},{blue}"
    );
    // The thumb is not drawn yet: the value does not change the track.
    let high = raster("<input type=range min=0 max=100 value=100>")?;
    assert_eq!(range.pixels, high.pixels, "no thumb painting yet");
    Ok(())
}

#[test]
fn button_like_inputs_paint_their_labels() -> TestResult {
    let submit = render_html(
        "<!doctype html><body style=\"margin:0\"><input type=submit value=Send>",
        &RenderOptions::new(200.0),
    )?;
    assert!(
        submit.diagnostics.glyph_runs > 0,
        "the submit label is shaped and painted"
    );
    let implicit = render_html(
        "<!doctype html><body style=\"margin:0\"><input type=submit>",
        &RenderOptions::new(200.0),
    )?;
    assert!(
        implicit.diagnostics.glyph_runs > 0,
        "the UA default Submit label is shaped and painted"
    );
    let reset = render_html(
        "<!doctype html><body style=\"margin:0\"><input type=reset>",
        &RenderOptions::new(200.0),
    )?;
    assert!(reset.diagnostics.glyph_runs > 0);
    let wide = raster("<input type=submit value=\"Subscribe\">")?;
    assert!(
        wide.dark_pixels(35, 0, 40, 30) > 0,
        "auto-sized submit button expands horizontally for its label instead of 0ch"
    );
    Ok(())
}

#[test]
fn date_time_fields_show_a_pattern_instead_of_failing_the_page() -> TestResult {
    let empty = raster("<input type=date>")?;
    let filled = raster("<input type=date value=\"2026-12-13\">")?;
    assert!(empty.dark_pixels(0, 0, 120, 24) > 0, "pattern is painted");
    assert_ne!(
        empty.pixels, filled.pixels,
        "a value changes the painted field"
    );
    Ok(())
}

#[test]
fn every_input_type_renders_without_erroring() -> TestResult {
    for kind in [
        "text",
        "search",
        "tel",
        "url",
        "email",
        "password",
        "date",
        "month",
        "week",
        "time",
        "datetime-local",
        "number",
        "range",
        "color",
        "checkbox",
        "radio",
        "file",
        "submit",
        "image",
        "reset",
        "button",
    ] {
        let page = render_html(
            &format!(
                "<!doctype html><body style=\"margin:0\"><input type=\"{kind}\" value=\"v\"><p>after</p></body>"
            ),
            &RenderOptions::new(200.0),
        )?;
        assert!(
            page.diagnostics.glyph_runs > 0,
            "type={kind} page paints its trailing paragraph"
        );
    }
    Ok(())
}
