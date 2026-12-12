//! Spec: CSS Backgrounds and Borders 3 §2.11.1–2.11.2, canvas backgrounds.

use ae_codec::decode_png;
use ae_raster::LinearColor;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type Pixel = [u8; 4];

const GREEN: Pixel = [0, 128, 0, 255];
const RED: Pixel = [255, 0, 0, 255];
const WHITE: Pixel = [255; 4];

fn check_canvas(
    markup: &str,
    background: LinearColor,
    expected: impl Fn(usize, usize) -> Pixel,
) -> TestResult {
    let options = RenderOptions {
        viewport_height: 40.0,
        canvas_covers_viewport: true,
        background,
        ..RenderOptions::new(48.0)
    };
    let page = render_html(&format!("<!doctype html>{markup}"), &options)?;
    let image = decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (48, 40));
    for (index, &pixel) in image.rgba().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 48, index / 48);
        assert_eq!(pixel, expected(x, y), "at ({x}, {y}) in {markup}");
    }
    Ok(())
}

#[test]
fn empty_body_background_covers_the_viewport_including_margins() -> TestResult {
    for markup in [
        "<body style='background-color:green'></body>",
        "<body style='height:0;margin:10px;background:green'></body>",
        "<style>body{background:green} :root :host{background:red!important}</style>",
    ] {
        check_canvas(markup, LinearColor::WHITE, |_, _| GREEN)?;
    }
    Ok(())
}

#[test]
fn body_image_repeats_from_root_padding_edge_across_the_canvas() -> TestResult {
    let tile = decode_png(include_bytes!("golden/network-page.png"))?;
    assert_eq!((tile.width(), tile.height()), (40, 32));
    let options = RenderOptions {
        document_dir: Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")),
        viewport_height: 40.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(48.0)
    };
    let page = render_html(
        "<!doctype html><style>
         html {border:2px solid transparent; padding:3px}
         body {margin:5px; height:6px; background-image:url(network-page.png)}
         </style>",
        &options,
    )?;
    assert_eq!(page.diagnostics.paint.unresolved_images, 0);
    let image = decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (48, 40));
    // The tile starts at (2, 2), one border width from the canvas origin.
    // The final pixel falls in the green area of the lower-right partial tile.
    let source = tile.rgba().as_chunks::<4>().0;
    for (index, &pixel) in image.rgba().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 48, index / 48);
        let tx = (x + 40 - 2) % 40;
        let ty = (y + 32 - 2) % 32;
        assert_eq!(pixel, source[ty * 40 + tx], "at ({x}, {y})");
    }
    Ok(())
}

#[test]
fn root_background_keeps_the_body_color_within_its_box() -> TestResult {
    check_canvas(
        "<style>html{background:green} body{margin:0 8px;height:12px;background:red}</style>",
        LinearColor::WHITE,
        |x, y| {
            if (8..40).contains(&x) && y < 12 {
                RED
            } else {
                GREEN
            }
        },
    )
}

#[test]
fn propagated_color_composites_once_under_content() -> TestResult {
    for source in ["html", "body"] {
        check_canvas(
            &format!(
                "<style>{source}{{background:rgba(255,0,0,0.5)}}
                 body{{margin:0 8px;height:20px}}</style>
                 <div style='width:12px;height:10px;background:green'></div>"
            ),
            LinearColor::TRANSPARENT,
            |x, y| {
                if (8..20).contains(&x) && y < 10 {
                    GREEN
                } else {
                    [255, 0, 0, 128]
                }
            },
        )?;
    }
    Ok(())
}

#[test]
fn containment_blocks_body_propagation_but_preserves_its_box() -> TestResult {
    for element in ["html", "body"] {
        for containment in ["layout", "style", "size", "paint"] {
            check_canvas(
                &format!(
                    "<style>{element}{{contain:{containment}}}
                     body{{margin:0 8px;height:12px;background:green}}</style>"
                ),
                LinearColor::WHITE,
                |x, y| {
                    if (8..40).contains(&x) && y < 12 {
                        GREEN
                    } else {
                        WHITE
                    }
                },
            )?;
        }
    }
    Ok(())
}

#[test]
fn elements_without_boxes_cannot_supply_the_canvas_color() -> TestResult {
    for rule in [
        "html{display:none;background:red}",
        "html{display:none} body{background:red}",
        "body{display:none;background:red}",
        "body{display:contents;background:red}",
    ] {
        check_canvas(
            &format!("<style>{rule}</style><body></body>"),
            LinearColor::WHITE,
            |_, _| WHITE,
        )?;
    }
    Ok(())
}

#[test]
fn typed_contrast_color_style_query_selects_the_canvas_color() -> TestResult {
    check_canvas(
        r#"<style>
        @property --contrast-color {
            syntax: "<color>";
            initial-value: white;
            inherits: true;
        }
        :root { --contrast-color: contrast-color(#000); }
        @container style(--contrast-color: white) {
            body { background: green; }
        }
        </style>"#,
        LinearColor::WHITE,
        |_, _| GREEN,
    )?;
    for (input, query, expected) in [
        ("black", "--ink: white", GREEN),
        ("black", "--ink:white", GREEN),
        ("white", "--ink: white", RED),
    ] {
        check_canvas(
            &format!(
                "<style>
                 @property --ink {{syntax:'<color>';inherits:true;initial-value:red}}
                 :root {{--ink:contrast-color({input})}}
                 body {{background:red}}
                 @container style({query}) {{body {{background:green}}}}
                 </style>"
            ),
            LinearColor::WHITE,
            |_, _| expected,
        )?;
    }
    Ok(())
}

#[test]
fn canvas_participates_in_root_opacity_but_not_body_opacity() -> TestResult {
    for markup in [
        "<style>html{background:red;opacity:.5}</style>",
        "<style>html{opacity:.5} body{background:red;opacity:.25}</style>",
    ] {
        check_canvas(markup, LinearColor::TRANSPARENT, |_, _| [255, 0, 0, 128])?;
    }
    Ok(())
}
