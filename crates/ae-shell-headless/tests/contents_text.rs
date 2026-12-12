//! Text inheritance through boxless elements. CSS Display 3 §2.5 and CSS Scoping §4.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn compare(actual: &str, reference: &str) -> TestResult {
    let options = RenderOptions::new(240.0);
    let render = |body: &str| {
        render_html(
            &format!("<!doctype html><body style='color:red'>{body}"),
            &options,
        )
    };
    let page = render(actual)?;
    let expected = render(reference)?;
    assert_eq!(page.diagnostics.missing_element_styles, 0);
    assert_eq!(page.diagnostics.text_fragments_without_style, 0);
    assert!(page.diagnostics.glyph_runs > 0);
    assert_eq!((page.width, page.height), (expected.width, expected.height));
    assert!(page.png == expected.png, "text inherited the wrong style");
    Ok(())
}

#[test]
fn adjacent_assigned_and_fallback_text_keep_their_slot_styles() -> TestResult {
    compare(
        "<div><template shadowrootmode=closed>A<slot style='color:green'></slot><slot name=b style='color:blue;font-size:24px'>C</slot>D</template>B</div>",
        "<div>A<span style='color:green'>B</span><span style='color:blue;font-size:24px'>C</span>D</div>",
    )
}

#[test]
fn contents_text_inherits_without_the_containers_box_properties() -> TestResult {
    compare(
        "<div>A<div style='display:contents;color:green;padding:20px;background:blue'>B<div style='display:contents;color:purple'>C</div>D</div>E</div>",
        "<div>A<span style='color:green'>B</span><span style='color:purple'>C</span><span style='color:green'>D</span>E</div>",
    )
}

#[test]
fn boxless_text_stays_in_one_anonymous_flex_item() -> TestResult {
    compare(
        "<div style='display:flex;gap:20px'>A<span style='display:contents;color:green'>B</span>C</div>",
        "<div style='display:flex;gap:20px'><div>A<span style='color:green'>B</span>C</div></div>",
    )
}

#[test]
fn generated_contents_keep_their_own_color_and_suppress_decoration() -> TestResult {
    compare(
        "<style>div,div::before,div::after{display:contents}div::before{content:'A';color:green;border:8px solid}div::after{content:'C';color:blue;padding:20px}</style><div>B</div>",
        "<span style='color:green'>A</span>B<span style='color:blue'>C</span>",
    )
}

#[test]
fn atomic_flex_width_adds_item_boxes_and_gaps_before_the_next_inline() -> TestResult {
    compare(
        "<span style='display:inline-flex;gap:4px;border:1px solid'><span style='width:13px;height:9px'></span><span style='width:17px;height:9px'></span></span><span>X</span>",
        "<span style='display:inline-block;width:34px;height:9px;border:1px solid'></span><span>X</span>",
    )
}
