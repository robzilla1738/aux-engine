//! Spec: CSS 2.2 §17.2.1 and §17.6.1, HTML §15.3.9.

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

#[test]
fn table_gutters_come_from_the_cascade() -> Result<(), Box<dyn std::error::Error>> {
    let options = RenderOptions {
        viewport_height: 20.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(30.0)
    };
    for (markup, left, top) in [
        ("<table><tr><td></td></tr></table>", 2, 2),
        (
            "<table style='border-spacing:initial'><tr><td></td></tr></table>",
            0,
            0,
        ),
        ("<div style='display:table'><i></i></div>", 0, 0),
        ("<div><i></i></div>", 0, 0),
        ("<div style='border-spacing:5px 3px'><i></i></div>", 5, 3),
    ] {
        let page = render_html(&format!("<!doctype html><style>
            body {{margin:0}} td,i {{display:table-cell; padding:0; background:green; width:8px; height:6px}}
            </style>{markup}"), &options)?;
        let image = decode_png(&page.png)?;
        for (index, &pixel) in image.rgba().as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (index % 30, index / 30);
            let inside = (left..left + 8).contains(&x) && (top..top + 6).contains(&y);
            assert_eq!(
                pixel,
                if inside { [0, 128, 0, 255] } else { [255; 4] },
                "{markup} at ({x}, {y})"
            );
        }
    }
    Ok(())
}
