//! The height of a line box.
//!
//! Spec: CSS 2.2 §10.8 — the box reaches from the highest inline box top to the
//! lowest inline box bottom, the strut being one of those boxes.

use std::path::PathBuf;

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The height of a green block holding one line of `content`, set in 20px Ahem
/// (ascent 16px, descent 4px) with `line_height`.
fn line_box_height(line_height: &str, content: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let fonts = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/fonts");
    let mut options = RenderOptions::with_resource_dirs(200.0, Some(fonts), None);
    options.viewport_height = 100.0;
    let page = render_html(
        &format!(
            "<!doctype html><style>@font-face {{ font-family: Ahem; src: url('Ahem.ttf') }} \
             body {{ margin: 0; background: white }} \
             div {{ width: 200px; background: rgb(0, 128, 0); font: 20px/{line_height} Ahem }} \
             span {{ font-size: 10px; line-height: 10px }}</style><div>{content}</div>"
        ),
        &options,
    )?;
    let image = ae_codec::decode_png(&page.png)?;
    let width = usize::try_from(image.width())?;
    let (pixels, _) = image.rgba().as_chunks::<4>();
    Ok(pixels
        .chunks(width)
        .filter(|row| row.last() == Some(&[0, 128, 0, 255]))
        .count())
}

#[test]
fn a_line_box_adds_the_largest_ascent_to_the_largest_descent() -> TestResult {
    // The lowered box reaches 12px below the baseline and the strut 16px above.
    let lowered = "x<span style='vertical-align: -10px'>x</span>";
    assert_eq!(line_box_height("20px", lowered)?, 28);
    // The raised box reaches 18px above the baseline and the strut 4px below.
    let raised = "x<span style='vertical-align: 10px'>x</span>";
    assert_eq!(line_box_height("20px", raised)?, 22);
    // Boxes on the baseline stay inside the strut.
    assert_eq!(line_box_height("20px", "x<span>x</span>")?, 20);
    Ok(())
}

/// The block size of a vertical green block holding an empty inline-block 30px
/// wide on a line of 20px Ahem.
fn vertical_line_width(writing_mode: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let fonts = PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/fonts");
    let mut options = RenderOptions::with_resource_dirs(200.0, Some(fonts), None);
    options.viewport_height = 100.0;
    let page = render_html(
        &format!(
            "<!doctype html><style>@font-face {{ font-family: Ahem; src: url('Ahem.ttf') }} \
             body {{ margin: 0; background: white }} \
             div {{ height: 40px; background: rgb(0, 128, 0); font: 20px/1 Ahem; \
             writing-mode: {writing_mode} }} \
             span {{ display: inline-block; width: 30px; height: 20px }}</style>\
             <div><span></span></div>"
        ),
        &options,
    )?;
    let image = ae_codec::decode_png(&page.png)?;
    let width = usize::try_from(image.width())?;
    let (pixels, _) = image.rgba().as_chunks::<4>();
    Ok(pixels
        .iter()
        .take(width)
        .filter(|pixel| **pixel == [0, 128, 0, 255])
        .count())
}

/// Spec: CSS Writing Modes 3 §4.1 — upright and mixed vertical text is centred
/// on the central baseline, so a box deeper than the strut has no room beside
/// it; sideways text keeps the alphabetic baseline and the strut's descent.
#[test]
fn a_vertical_line_box_follows_its_dominant_baseline() -> TestResult {
    assert_eq!(vertical_line_width("vertical-rl")?, 30);
    assert_eq!(vertical_line_width("sideways-rl")?, 34);
    Ok(())
}

/// A `line-height` below the content height gives boxes a negative descent,
/// which is not the same as none.
#[test]
fn a_line_box_keeps_negative_half_leading() -> TestResult {
    assert_eq!(line_box_height("0", "x")?, 0);
    assert_eq!(line_box_height("4px", "x")?, 4);
    Ok(())
}
