//! CSS Lists 3 §§3.2–3.5, 4.4. Compare the marker margin to independent
//! lines of ordinary text with the expected glyphs, spacing and baselines.

use std::fmt::Write as _;

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const MARGIN: usize = 96;
const WIDTH: usize = 200;

fn marker_margin(body: &str) -> TestResult<Vec<u8>> {
    let html = format!(
        r"<!doctype html><style>
        body, ol, ul {{ margin:0; padding:0; }}
        body {{ font:20px/30px monospace; color:green; }}
        ul,ol {{padding-left:{MARGIN}px}}
        .reference {{width:{MARGIN}px; text-align:right; white-space:pre}}
        </style>{body}"
    );
    let page = render_html(&html, &RenderOptions::new(200.0))?;
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = ae_codec::decode_png(&page.png)?;
    assert_eq!(usize::try_from(image.width())?, WIDTH);
    Ok(image
        .rgba()
        .as_chunks::<{ WIDTH * 4 }>()
        .0
        .iter()
        .flat_map(|row| row[..MARGIN * 4].iter().copied())
        .collect())
}

fn check_text(body: &str, expected: &[&str]) -> TestResult {
    let actual = marker_margin(body)?;
    let mut lines = String::new();
    for line in expected {
        write!(lines, "<div class='reference'>{line}</div>")?;
    }
    let reference = marker_margin(&lines)?;
    assert!(
        reference.iter().any(|channel| *channel != 255),
        "empty control"
    );
    assert_eq!(actual.len(), reference.len());
    let differences = actual
        .iter()
        .zip(&reference)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(differences, 0, "{body} should render {expected:?}");
    Ok(())
}

#[test]
fn decimal_markers_use_list_start_item_value_and_increment() -> TestResult {
    check_text(
        "<ol start=9><li>A<li>B<li value=-2>C<li>D</ol>",
        &["9. ", "10. ", "-2. ", "-1. "],
    )?;
    check_text(
        "<ol reversed><li>A<li style='display:none'>hidden<li>B<li>C</ol>",
        &["3. ", "2. ", "1. "],
    )?;
    check_text(
        "<ol reversed start=12><li>A<li value=6>B<li>C</ol>",
        &["12. ", "6. ", "5. "],
    )?;
    Ok(())
}

#[test]
fn scoped_counter_symbols_have_distinct_ink_and_match_ordinary_text() -> TestResult {
    let list = |symbol: &str| {
        format!(
            "<style>@counter-style token {{system:cyclic;symbols:'{symbol}'}} ul {{list-style-type:token}}</style><ul><li>same</ul>"
        )
    };
    let first = list("X");
    let second = list("O");
    assert_ne!(marker_margin(&first)?, marker_margin(&second)?);
    check_text(&first, &["X. "])?;
    check_text(&second, &["O. "])
}

#[test]
fn image_precedence_and_multiline_content_keep_ordinal_positions() -> TestResult {
    check_text(
        "<ol><li style='list-style-image: image(transparent)'>A<li>B<br>C<li>D</ol>",
        &[" ", "2. ", " ", "3. "],
    )
}

#[test]
fn string_marker_shares_the_baseline_of_the_first_formatted_line() -> TestResult {
    check_text(
        "<ul><li style=\"list-style-type:'Z. '\">A<br>B</li></ul>",
        &["Z. ", " "],
    )
}

#[test]
fn paused_shadow_animation_overrides_document_counters_at_half() -> TestResult {
    let template = |delay: &str| {
        format!(
            r"<style>
         @counter-style west {{system: cyclic; symbols: 'A'}}
         @counter-style east {{system: cyclic; symbols: 'B'}}
         </style>
         <div><template shadowrootmode='closed'><style>
         @counter-style west {{system: cyclic; symbols: 'W'}}
         @counter-style east {{system: cyclic; symbols: 'E'}}
         @keyframes choose {{ from {{list-style-type:west}} to {{list-style-type:east}} }}
         ul {{padding-left:{MARGIN}px; margin:0; animation:choose 4s {delay} linear paused}}
         </style><ul><li>same</li></ul></template></div>"
        )
    };
    check_text(&template("-1.99s"), &["W. "])?;
    check_text(&template("-2s"), &["E. "])
}

/// CSS Shadow 1, Shadow DOM and CSS Names. Each reference in a counter
/// chain starts in the tree that supplied that particular descriptor.
#[test]
fn outer_counter_extends_and_fallback_keep_their_declaring_scope() -> TestResult {
    let body = format!(
        r"<style>
          @counter-style base {{system:cyclic; symbols:'A'}}
          @counter-style derived {{system:extends base; prefix:'+'}}
          @counter-style limited {{system:fixed; symbols:'B'; fallback:base}}
        </style>
        <div><template shadowrootmode='closed'>
          <style>
            @counter-style base {{system:cyclic; symbols:'X'}}
            @counter-style indirect {{system:extends limited; prefix:'-'}}
            ol {{margin:0; padding-left:{MARGIN}px}}
            .local {{list-style-type:base}}
            .external {{list-style-type:derived}}
            .limited {{list-style-type:limited}}
            .indirect {{list-style-type:indirect}}
          </style>
          <ol>
            <li class='limited'>base</li>
            <li class='limited'>fallback</li>
            <li class='indirect'>chain</li>
            <li class='external'>extends</li>
            <li class='local'>local</li>
          </ol>
        </template></div>"
    );
    check_text(&body, &["B. ", "A. ", "-A. ", "+A. ", "X. "])
}

#[test]
fn inherited_outer_keyframes_resolve_counter_names_in_the_document() -> TestResult {
    let body = format!(
        r"<style>
          @counter-style token {{system:cyclic; symbols:'D'}}
          @keyframes choose {{from {{list-style-type:decimal}} to {{list-style-type:token}}}}
        </style>
        <div><template shadowrootmode='open'>
          <style>@counter-style token {{system:cyclic; symbols:'P'}}</style>
          <div><template shadowrootmode='closed'>
            <style>
              @counter-style token {{system:cyclic; symbols:'C'}}
              ul {{padding-left:{MARGIN}px; margin:0; animation:choose 2s -1.5s linear paused}}
              .local {{list-style-type:token}}
            </style>
            <ul><li>anim</li><li class='local'>local</li></ul>
          </template></div>
        </template></div>"
    );
    check_text(&body, &["D. ", "C. "])
}
