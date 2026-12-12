//! Spec: SVG 2 §§5.5, 11.2 and 11.5, CSS Display 3 Appendix B.2.
//! Ahem's square ink extends 0.8em above and 0.2em below the baseline.

use std::path::PathBuf;

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type Pixel = [u8; 4];

const GREEN: Pixel = [0, 128, 0, 255];
const RED: Pixel = [255, 0, 0, 255];
const BLACK: Pixel = [0, 0, 0, 255];
const WHITE: Pixel = [255; 4];

fn check(body: &str, expected: impl Fn(usize, usize) -> Pixel) -> TestResult {
    let options = RenderOptions {
        server_root: Some(PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt")),
        viewport_height: 60.0,
        canvas_covers_viewport: true,
        ..RenderOptions::new(140.0)
    };
    let page = render_html(
        &format!(
            "<!doctype html><link rel='stylesheet' href='/fonts/ahem.css'>
             <style>body{{margin:0}}svg{{display:block}}</style>{body}"
        ),
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
    assert!(page.diagnostics.glyph_runs > 0);
    let image = ae_codec::decode_png(&page.png)?;
    assert_eq!((image.width(), image.height()), (140, 60));
    for (index, &pixel) in image.rgba().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 140, index / 140);
        assert_eq!(pixel, expected(x, y), "pixel ({x},{y}) in {body}");
    }
    Ok(())
}

#[test]
fn boxless_span_keeps_the_parent_baseline_and_its_own_fill() -> TestResult {
    check(
        "<svg width='140' height='60' font-family='Ahem' font-size='20'>
          <text x='10' y='42'>X<tspan baseline-shift='20'>X<tspan style='display:contents;fill:green;opacity:0' dx='30'>XX</tspan>X</tspan>X</text>
         </svg>",
        |x, y| match (x,y) {
            (10..30 | 110..130, 26..46) | (30..50 | 90..110, 6..26) => BLACK,
            (50..90, 6..26) => GREEN,
            _ => WHITE,
        },
    )
}

#[test]
fn text_children_stay_inline_and_hidden_ink_advances_only_for_visibility() -> TestResult {
    check(
        "<svg width='140' height='60'>
          <text x='0' y='20' style='font:20px/1 Ahem;fill:green'><tspan style='display:block'>A</tspan><tspan style='display:inline-block'>B</tspan><tspan style='display:table-cell'>C</tspan><tspan style='display:flex'>D</tspan><tspan style='display:none'>E</tspan><tspan visibility='hidden'>F</tspan>G</text>
         </svg>",
        |x,y| if (x < 80 || (100..120).contains(&x)) && (4..24).contains(&y) { GREEN } else { WHITE },
    )
}

#[test]
fn local_text_instances_keep_coordinates_and_paint_in_source_order() -> TestResult {
    check(
        r##"<svg width="75" height="60" font-family="Ahem" font-size="20">
         <defs><text id="label" x="20" y="20">T</text></defs>
         <use xlink:href="#label" x="20" fill="green"/>
         <rect x="50" width="20" height="30" fill="red"/>
         <use href="#label" x="40"/>
         <text style="display:contents" y="55">NO</text>
         </svg><svg style="display:contents"><text y="20">NO</text></svg>"##,
        |x, y| match (x, y) {
            (40..50, 4..24) => GREEN,
            (60..75, 4..24) => BLACK,
            (50..70, 0..30) => RED,
            _ => WHITE,
        },
    )
}

#[test]
fn scaled_viewbox_and_collapsed_spaces_preserve_advances_across_fill_changes() -> TestResult {
    check(
        "<svg width='140' height='60' viewBox='0 0 70 30' font-size='10' font-family='Ahem'>
         <text x='5' y='12'> A  <tspan fill='red'> B </tspan>  C </text></svg>",
        |x, y| match (x, y) {
            (10..30 | 90..110, 8..28) => BLACK,
            (50..70, 8..28) => RED,
            _ => WHITE,
        },
    )
}
