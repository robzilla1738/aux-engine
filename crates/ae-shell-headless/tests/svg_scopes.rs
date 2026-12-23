//! SVG 2 §8.2, §10.2, CSS Masking §5.1 and CSS Scoping §3.5.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn compare(markup: &str, reference: &str) -> TestResult {
    let render = |body: &str| {
        render_html(
            &format!("<!doctype html><body style='margin:0'>{body}"),
            &RenderOptions::new(80.0),
        )
    };
    let actual = render(markup)?;
    assert_eq!(actual.diagnostics.script_errors, 0);
    assert_eq!(actual.diagnostics.unsupported_svg_elements, 0);
    assert!(
        actual.png == render(reference)?.png,
        "SVG differs from reference"
    );
    Ok(())
}

#[test]
fn forward_references_select_the_first_id_in_their_own_tree() -> TestResult {
    compare(
        r#"<svg style="display:block" width="80" height="20" viewBox="0 0 40 10">
        <rect width="100%" height="100%" fill="green" clip-path="url(#cut)"/>
        <defs><clipPath id="cut"><rect width="10" height="10"/></clipPath></defs>
        <clipPath id="cut"><rect width="40" height="10"/></clipPath></svg>
        <div><template shadowrootmode="closed">
        <svg style="display:block" width="80" height="20">
        <g fill="blue"><rect width="80" height="20" clip-path="url('#cut')"/></g>
        <clipPath id="cut"><rect x="50" width="30" height="20"/></clipPath></svg>
        </template></div>"#,
        "<div style='width:20px;height:20px;background:green'></div><div style='margin-left:50px;height:20px;background:blue'></div>",
    )
}

#[test]
fn missing_local_reference_never_uses_the_documents_empty_clip() -> TestResult {
    compare(
        r#"<svg style="display:block" width="80" height="15">
        <rect width="80" height="15" fill="red" clip-path="url(#empty)"/>
        <clipPath id="empty"></clipPath></svg>
        <div><template shadowrootmode="open">
        <svg style="display:block" width="80" height="15">
        <rect width="80" height="15" fill="green" clip-path="url(#empty)"/></svg>
        </template></div>"#,
        "<div style='height:15px'></div><div style='height:15px;background:green'></div>",
    )
}

#[test]
fn slotted_svg_keeps_light_tree_ids_and_unions_overlapping_regions() -> TestResult {
    compare(
        r#"<div><template shadowrootmode="open">
        <svg style="display:none"><clipPath id="cut"></clipPath></svg><slot></slot>
        </template>
        <svg style="display:block" width="80" height="20">
        <rect width="80" height="20" fill="rgba(0, 0, 255, 0.5)" clip-path="url(#cut)"/></svg></div>
        <svg style="display:none"><clipPath id="cut">
        <rect x="10" width="30" height="20"/><rect x="30" width="35" height="20"/>
        </clipPath></svg>"#,
        "<div style='margin-left:10px;width:55px;height:20px;background:rgba(0,0,255,0.5)'></div>",
    )
}

#[test]
fn viewport_crops_rounded_rectangles_without_moving_their_corners() -> TestResult {
    compare(
        r"<svg style='display:block;margin-left:20px' width='40' height='20'>
        <rect x='-10' width='60' height='20' rx='10' fill='green'/></svg>",
        "<div style='margin-left:20px;width:40px;height:20px;background:green'></div>",
    )
}

#[test]
fn supported_svg_transforms_position_and_scale_shapes() -> TestResult {
    compare(
        r#"<svg style="display:block" width="80" height="20">
        <g transform="translate(20)"><rect width="20" height="20" fill="green"/></g>
        <rect transform="scale(2)" x="20" width="10" height="10" fill="blue"/></svg>
        <svg style="display:block" width="80" height="20" transform="translate(10)">
        <rect width="20" height="20" fill="green"/></svg>"#,
        "<div style='height:20px'><div style='display:inline-block;margin-left:20px;width:20px;height:20px;background:green'></div><div style='display:inline-block;width:20px;height:20px;background:blue'></div></div><div style='margin-left:10px;width:20px;height:20px;background:green'></div>",
    )
}

#[test]
fn css_transforms_place_shapes_and_an_invalid_root_transform_is_counted() -> TestResult {
    let render = |body: &str| {
        render_html(
            &format!("<!doctype html><body style='margin:0'>{body}"),
            &RenderOptions::new(80.0),
        )
    };
    let actual = render(
        r#"<svg style="display:block" width="80" height="20">
        <rect style="transform:translateX(5px)" width="30" height="20" fill="red"/>
        <clipPath id="cut"><rect transform="scale(2)" width="10" height="10"/></clipPath>
        <rect width="80" height="20" fill="blue" clip-path="url(#cut)"/>
        <rect x="60" width="20" height="20" fill="green"/></svg>
        <svg style="display:block" width="80" height="20" transform="bogus(10)">
        <rect width="80" height="20" fill="red"/></svg>"#,
    )?;
    // Spec: SVG 2 §8.5 & CSS Masking 1 §5.1 — the `scale(2)` clip shape is a
    // 20x20 region, so the blue rect paints clipped to it over the red rect,
    // which its declaration moves to 5..35. The invalid root transform stays
    // refused and counted.
    let reference = render(
        "<div style='height:20px'><div style='display:inline-block;width:20px;height:20px;background:blue'></div><div style='display:inline-block;width:15px;height:20px;background:red'></div><div style='display:inline-block;margin-left:25px;width:20px;height:20px;background:green'></div></div><div style='height:20px'></div>",
    )?;
    assert_eq!(actual.diagnostics.unsupported_svg_elements, 1);
    assert_eq!(actual.png, reference.png);
    Ok(())
}

#[test]
fn zero_and_nonzero_css_transforms_both_place_their_groups() -> TestResult {
    compare(
        r#"<style>.zero { transform: translate(calc(0 * 6px)); }</style>
        <svg style="display:block" width="80" height="20">
          <g class="zero"><rect width="80" height="20" fill="green"/></g>
        </svg>"#,
        "<div style='width:80px;height:20px;background:green'></div>",
    )?;
    compare(
        r#"<style>.move { transform: translateX(5px); }</style>
        <svg style="display:block" width="80" height="20">
          <rect class="move" width="40" height="20" fill="green"/>
        </svg>"#,
        "<div style='margin-left:5px;width:40px;height:20px;background:green'></div>",
    )
}
