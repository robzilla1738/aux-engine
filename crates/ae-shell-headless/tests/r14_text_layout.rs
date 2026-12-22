//! End-to-end rendering regression tests for R14 text layout & decoration features.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), String>;

fn render(html: &str) -> Result<Vec<u8>, String> {
    let mut opts = RenderOptions::new(320.0);
    opts.viewport_height = 240.0;
    render_html(html, &opts)
        .map(|page| page.png)
        .map_err(|e| e.to_string())
}

#[test]
fn r14_text_shadow_and_emphasis_change_rendered_pixels() -> TestResult {
    let plain =
        render("<!doctype html><body><p style='margin:20px;font-size:24px'>Hello</p></body>")?;
    let shadow = render(
        "<!doctype html><body><p style='margin:20px;font-size:24px;text-shadow:4px 4px 0 red'>Hello</p></body>",
    )?;
    assert_ne!(plain, shadow, "text-shadow must alter rendered output");

    let blur_shadow = render(
        "<!doctype html><body><p style='margin:20px;font-size:24px;text-shadow:4px 4px 4px red'>Hello</p></body>",
    )?;
    assert_ne!(
        shadow, blur_shadow,
        "blurred text-shadow must differ from crisp shadow"
    );

    let emphasis = render(
        "<!doctype html><body><p style='margin:20px;font-size:24px;text-emphasis:filled circle green'>Hello</p></body>",
    )?;
    assert_ne!(plain, emphasis, "text-emphasis must alter rendered output");
    Ok(())
}

#[test]
fn r14_autospace_hyphens_wrap_style_initial_letter_and_line_clamp_render() -> TestResult {
    let no_auto = render(
        "<!doctype html><body><p style='font-size:20px;text-autospace:no-autospace'>国A1国</p></body>",
    )?;
    let auto = render(
        "<!doctype html><body><p style='font-size:20px;text-autospace:normal'>国A1国</p></body>",
    )?;
    assert_ne!(
        no_auto, auto,
        "text-autospace: normal must add spacing vs no-autospace"
    );

    let no_hyphens = render(
        "<!doctype html><body><div style='width:60px;font-size:16px;hyphens:none'>super\u{00AD}cali</div></body>",
    )?;
    let manual_hyphens = render(
        "<!doctype html><body><div style='width:60px;font-size:16px;hyphens:manual;hyphenate-character:\"-\"'>super\u{00AD}cali</div></body>",
    )?;
    assert_ne!(
        no_hyphens, manual_hyphens,
        "hyphens: manual must break at U+00AD and draw hyphenate-character"
    );

    let auto_wrap = render(
        "<!doctype html><body><div style='width:240px;font-size:16px;text-wrap-style:auto'>one two three four five six seven eight</div></body>",
    )?;
    let balanced = render(
        "<!doctype html><body><div style='width:240px;font-size:16px;text-wrap-style:balance'>one two three four five six seven eight</div></body>",
    )?;
    assert_ne!(
        auto_wrap, balanced,
        "text-wrap-style: balance must rebalance wrapped lines"
    );

    let pretty = render(
        "<!doctype html><body><div style='width:240px;font-size:16px;text-wrap-style:pretty'>one two three four five six seven eight</div></body>",
    )?;
    assert_ne!(pretty.len(), 0);

    let no_il = render(
        "<!doctype html><body><div style='width:200px;font-size:16px;line-height:20px'>Abc def ghi jkl mno pqr stu</div></body>",
    )?;
    let with_il = render(
        "<!doctype html><body><style>.p::first-letter{initial-letter:3 drop;font-size:100px;color:green}</style><div class='p' style='width:200px;font-size:16px;line-height:20px'>Abc def ghi jkl mno pqr stu</div></body>",
    )?;
    assert_ne!(
        no_il, with_il,
        "initial-letter: 3 drop must visibly scale and drop ::first-letter"
    );

    let unclamped = render(
        "<!doctype html><body><div style='width:120px;font-size:16px'>one two three four five six seven eight nine ten</div></body>",
    )?;
    let clamped = render(
        "<!doctype html><body><div style='width:120px;font-size:16px;line-clamp:2'>one two three four five six seven eight nine ten</div></body>",
    )?;
    assert_ne!(
        unclamped, clamped,
        "line-clamp: 2 must clamp lines and add block ellipsis"
    );
    Ok(())
}
