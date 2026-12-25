//! Non-solid text decoration styles paint their UA patterns.
//!
//! Spec: CSS Text Decoration 3 §2.4 (double, dotted, dashed, wavy line
//! styles; the exact dot and dash pattern is UA-defined).

use ae_codec::decode_png;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn render(css: &str, text: &str) -> Result<ae_codec::Image, Box<dyn std::error::Error>> {
    let mut options = RenderOptions::new(160.0);
    options.viewport_height = 80.0;
    options.canvas_covers_viewport = true;
    let page = render_html(
        &format!(
            "<!doctype html><html><head><style>p{{margin:0;font-size:32px;{css}}}\
             </style></head><body><p>{text}</p></body></html>"
        ),
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    Ok(decode_png(&page.png)?)
}

fn colored_pixels(image: &ae_codec::Image, color: [u8; 3]) -> usize {
    image
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| {
            pixel[0].abs_diff(color[0]) < 40
                && pixel[1].abs_diff(color[1]) < 40
                && pixel[2].abs_diff(color[2]) < 40
        })
        .count()
}

#[test]
fn dotted_and_dashed_underlines_paint_patterns_instead_of_refusing() -> TestResult {
    let dotted = render(
        "text-decoration-line:underline;text-decoration-style:dotted;text-decoration-color:#cc0000",
        "Dotted",
    )?;
    let dashed = render(
        "text-decoration-line:underline;text-decoration-style:dashed;text-decoration-color:#00aa00",
        "Dashed",
    )?;
    let dotted_ink = colored_pixels(&dotted, [0xcc, 0, 0]);
    let dashed_ink = colored_pixels(&dashed, [0, 0xaa, 0]);
    assert!(dotted_ink > 10, "dotted underline paints: {dotted_ink}");
    assert!(dashed_ink > 10, "dashed underline paints: {dashed_ink}");
    // A dashed pattern leaves a longer stroke per period than a dotted one.
    assert!(
        dashed_ink > dotted_ink,
        "dashed {dashed_ink} should cover more than dotted {dotted_ink}"
    );
    // The pattern is not a solid bar: fewer ink pixels than the glyph width.
    assert!(dotted_ink < 160, "dotted stays a pattern: {dotted_ink}");
    Ok(())
}

#[test]
fn double_underline_paints_two_strokes() -> TestResult {
    let solid = render(
        "text-decoration-line:underline;text-decoration-style:solid;text-decoration-color:#0000cc",
        "Line",
    )?;
    let double = render(
        "text-decoration-line:underline;text-decoration-style:double;text-decoration-color:#0000cc",
        "Line",
    )?;
    let solid_ink = colored_pixels(&solid, [0, 0, 0xcc]);
    let double_ink = colored_pixels(&double, [0, 0, 0xcc]);
    assert!(solid_ink > 10 && double_ink > 10);
    // Two strokes have a clear row between them; a single line has none.
    let strokes = |image: &ae_codec::Image| -> usize {
        let width = usize::try_from(image.width()).unwrap_or(1).max(1);
        let rows: std::collections::BTreeSet<usize> = image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, pixel)| pixel[2] > 150 && pixel[0] < 80)
            .map(|(index, _)| index / width)
            .collect();
        rows.iter()
            .filter(|&&row| row == 0 || !rows.contains(&(row - 1)))
            .count()
    };
    assert_eq!(strokes(&solid), 1, "a solid underline is one line");
    assert_eq!(strokes(&double), 2, "a double underline is two lines");
    Ok(())
}
