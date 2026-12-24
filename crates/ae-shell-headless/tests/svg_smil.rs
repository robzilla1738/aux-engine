//! SVG SMIL animation sampling over the headless renderer.
//!
//! Spec: SVG 1.1 §19 and SMIL Animation 1.0.

use std::error::Error;

use ae_codec::Image;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn render(body: &str) -> TestResult<Image> {
    let page = render_html(
        &format!("<!doctype html><style>body{{margin:0}} svg{{display:block}}</style><body>{body}"),
        &RenderOptions::new(80.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
    Ok(ae_codec::decode_png(&page.png)?)
}

fn assert_same(actual: &Image, expected: &Image, what: &str) {
    assert_eq!(actual.rgba(), expected.rgba(), "{what}");
}

#[test]
fn smil_animates_text_fill() -> TestResult {
    let actual = render(
        r#"<svg width="40" height="20"><text x="2" y="16" font-size="14" fill="red">
        <animate attributeName="fill" begin="-1s" dur="1s" to="green" fill="freeze"/>H</text></svg>"#,
    )?;
    let green = render(
        r#"<svg width="40" height="20"><text x="2" y="16" font-size="14" fill="green">H</text></svg>"#,
    )?;
    assert_same(&actual, &green, "animated fill on text");
    Ok(())
}

#[test]
fn smil_animates_text_opacity_and_visibility() -> TestResult {
    let actual = render(
        r#"<svg width="40" height="20"><text x="2" y="16" font-size="14" fill="green" opacity="1">
        <animate attributeName="opacity" begin="-1s" dur="1s" from="1" to="0.5" fill="freeze"/>H</text></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="40" height="20"><text x="2" y="16" font-size="14" fill="green" opacity="0.5">H</text></svg>"#,
    )?;
    assert_same(&actual, &expected, "animated opacity on text");
    Ok(())
}

#[test]
fn smil_animates_outer_svg_transform() -> TestResult {
    let actual = render(
        r#"<svg width="20" height="10"><animateTransform attributeName="transform" type="translate"
        begin="-1s" dur="1s" from="0 0" to="10 0" fill="freeze"/>
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    let shifted = render(
        r#"<svg width="20" height="10" style="margin-left:10px"><rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    assert_same(&actual, &shifted, "animated root transform");
    Ok(())
}

#[test]
fn smil_animates_outer_svg_transform_beyond_its_box() -> TestResult {
    let actual = render(
        r#"<svg width="20" height="10"><animateTransform attributeName="transform" type="translate"
        begin="-1s" dur="1s" from="0 0" to="30 0" fill="freeze"/>
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    let shifted = render(
        r#"<svg width="20" height="10" style="margin-left:30px"><rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    assert_same(&actual, &shifted, "animated root transform beyond box");
    Ok(())
}

#[test]
fn smil_transform_overrides_css_transform() -> TestResult {
    let actual = render(
        r#"<svg width="30" height="10"><rect width="10" height="10" fill="blue"
        style="transform:translate(0px)"><animateTransform attributeName="transform" type="translate"
        begin="-1s" dur="1s" from="0 0" to="20 0" fill="freeze"/></rect></svg>"#,
    )?;
    let shifted = render(
        r#"<svg width="30" height="10"><rect x="20" width="10" height="10" fill="blue"/></svg>"#,
    )?;
    assert_same(&actual, &shifted, "animation overrides CSS transform");
    Ok(())
}

#[test]
fn additive_transforms_sum() -> TestResult {
    let actual = render(
        r#"<svg width="40" height="10"><rect width="10" height="10" fill="blue">
        <animateTransform attributeName="transform" type="translate" begin="-1s" dur="1s"
          from="0 0" to="10 0" fill="freeze" additive="sum"/>
        <animateTransform attributeName="transform" type="translate" begin="-1s" dur="1s"
          from="0 0" to="10 0" fill="freeze" additive="sum"/>
        </rect></svg>"#,
    )?;
    let shifted = render(
        r#"<svg width="40" height="10"><rect x="20" width="10" height="10" fill="blue"/></svg>"#,
    )?;
    assert_same(&actual, &shifted, "additive transforms both apply");
    Ok(())
}

#[test]
fn additive_transform_adds_to_static_and_non_additive_replaces() -> TestResult {
    let with_base = render(
        r#"<svg width="40" height="10"><rect transform="translate(5 0)" width="10" height="10" fill="blue">
        <animateTransform attributeName="transform" type="translate" begin="-1s" dur="1s"
          from="0 0" to="10 0" fill="freeze" additive="sum"/>
        </rect></svg>"#,
    )?;
    let base_expected = render(
        r#"<svg width="40" height="10"><rect x="15" width="10" height="10" fill="blue"/></svg>"#,
    )?;
    assert_same(
        &with_base,
        &base_expected,
        "additive adds to base transform",
    );

    let replaced = render(
        r#"<svg width="40" height="10"><rect width="10" height="10" fill="blue">
        <animateTransform attributeName="transform" type="translate" begin="-1s" dur="1s"
          from="0 0" to="10 0" fill="freeze" additive="sum"/>
        <animateTransform attributeName="transform" type="translate" begin="-1s" dur="1s"
          from="0 0" to="5 0" fill="freeze"/>
        </rect></svg>"#,
    )?;
    let replace_expected = render(
        r#"<svg width="40" height="10"><rect x="5" width="10" height="10" fill="blue"/></svg>"#,
    )?;
    assert_same(
        &replaced,
        &replace_expected,
        "non-additive replaces additive",
    );
    Ok(())
}

#[test]
fn smil_animates_shape_geometry_paint_and_opacity() -> TestResult {
    let actual = render(
        r#"<svg width="40" height="20">
        <rect width="5" height="5" fill="red" opacity="1">
          <animate attributeName="x" begin="-1s" dur="1s" from="0" to="20" fill="freeze"/>
          <animate attributeName="width" begin="-1s" dur="1s" from="5" to="10" fill="freeze"/>
          <animate attributeName="height" begin="-1s" dur="1s" from="5" to="10" fill="freeze"/>
          <animate attributeName="fill" begin="-1s" dur="1s" from="red" to="green" fill="freeze"/>
          <animate attributeName="opacity" begin="-1s" dur="1s" from="1" to="0.5" fill="freeze"/>
        </rect>
        <circle cx="0" cy="10" r="2" fill="blue">
          <animate attributeName="cx" begin="-1s" dur="1s" from="0" to="30" fill="freeze"/>
          <animate attributeName="r" begin="-1s" dur="1s" from="2" to="5" fill="freeze"/>
        </circle></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="40" height="20">
        <rect x="20" width="10" height="10" fill="green" opacity="0.5"/>
        <circle cx="30" cy="10" r="5" fill="blue"/></svg>"#,
    )?;
    assert_same(&actual, &expected, "animated geometry, paint, and opacity");
    Ok(())
}

#[test]
fn smil_transform_respects_css_transform_origin() -> TestResult {
    let animated = render(
        r#"<svg width="40" height="30"><rect x="10" y="10" width="10" height="10" fill="green"
        style="transform-origin: 10px 10px"><animateTransform attributeName="transform"
        type="rotate" begin="-1s" dur="1s" from="0" to="90" fill="freeze"/></rect></svg>"#,
    )?;
    let static_rotated = render(
        r#"<svg width="40" height="30"><rect x="10" y="10" width="10" height="10" fill="green"
        transform="rotate(90)" style="transform-origin: 10px 10px"/></svg>"#,
    )?;
    let ink = |image: &Image| {
        image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 16 && px[1] > 100 && px[2] < 16)
            .count()
    };
    let (animated_ink, static_ink) = (ink(&animated), ink(&static_rotated));
    assert!(
        static_ink > 50,
        "static reference must show the rotated rect: {static_ink}"
    );
    assert_eq!(
        animated_ink, static_ink,
        "animated transform must apply with CSS transform-origin like the static attribute"
    );
    Ok(())
}

#[test]
fn smil_animates_root_svg_size_in_headless_render() -> TestResult {
    let animated = render(
        r#"<svg width="20" height="10"><animate attributeName="width" begin="-1s" dur="1s"
        from="20" to="40" fill="freeze"/><rect width="100%" height="10" fill="green"/></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="40" height="10"><rect width="100%" height="10" fill="green"/></svg>"#,
    )?;
    assert_same(
        &animated,
        &expected,
        "animated root width must resize the SVG box and percentage content",
    );
    Ok(())
}

#[test]
fn smil_rotates_the_outer_svg_box_like_the_static_attribute() -> TestResult {
    let animated = render(
        r#"<svg width="20" height="10"><animateTransform attributeName="transform" type="rotate"
        begin="-1s" dur="1s" from="0" to="90" fill="freeze"/>
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="20" height="10" transform="rotate(90)">
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    assert_same(
        &animated,
        &expected,
        "animated outer rotate must match static transform attribute",
    );
    Ok(())
}

#[test]
fn smil_identity_transform_overrides_static_root_transform() -> TestResult {
    let animated = render(
        r#"<svg width="20" height="10" style="transform:translate(10px)">
        <animateTransform attributeName="transform" type="translate"
          begin="-1s" dur="1s" from="0 0" to="0 0" fill="freeze"/>
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    let expected =
        render(r#"<svg width="20" height="10"><rect width="10" height="10" fill="green"/></svg>"#)?;
    assert_same(
        &animated,
        &expected,
        "identity SMIL transform must override the static root transform",
    );
    Ok(())
}

#[test]
fn smil_identity_transform_keeps_css_translate_longhand() -> TestResult {
    let animated = render(
        r#"<svg width="20" height="10" style="translate:5px; transform:translate(10px)">
        <animateTransform attributeName="transform" type="translate"
          begin="-1s" dur="1s" from="0 0" to="0 0" fill="freeze"/>
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="20" height="10" style="translate:5px">
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    assert_same(
        &animated,
        &expected,
        "SMIL transform replaces only the transform property, keeping CSS longhands",
    );
    Ok(())
}

#[test]
fn smil_animates_stroke_and_root_viewbox() -> TestResult {
    let actual = render(
        r#"<svg width="40" height="20" viewBox="0 0 20 10">
        <animate attributeName="viewBox" begin="-1s" dur="1s" from="0 0 20 10"
          to="0 0 10 5" fill="freeze"/>
        <path d="M2 2H8" fill="none" stroke="red" stroke-width="1">
          <animate attributeName="stroke" begin="-1s" dur="1s" from="red" to="green"
            fill="freeze"/>
        </path>
        <text x="2" y="8" font-size="3" fill="blue">H</text></svg>"#,
    )?;
    let expected = render(
        r#"<svg width="40" height="20" viewBox="0 0 10 5">
        <path d="M2 2H8" fill="none" stroke="green" stroke-width="1"/>
        <text x="2" y="8" font-size="3" fill="blue">H</text></svg>"#,
    )?;
    assert_same(&actual, &expected, "animated stroke and root viewBox");
    Ok(())
}
