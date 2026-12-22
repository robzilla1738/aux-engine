//! SVG 2 §§13–14 and Filter Effects 1 §§9.10 and 9.13.
//! Compare against independent channel values and plain CSS boxes.

use ae_codec::Image;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn render(body: &str) -> TestResult<Image> {
    let page = render_html(
        &format!(
            "<!doctype html><style>body{{margin:0}} svg,a{{display:block}}</style><body>{body}"
        ),
        &RenderOptions::new(80.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
    Ok(ae_codec::decode_png(&page.png)?)
}

fn sample(image: &Image, x: u32, y: u32, expected: [u8; 3]) -> TestResult {
    assert!(x < image.width() && y < image.height());
    let index = usize::try_from(y * image.width() + x)? * 4;
    let actual = &image.rgba()[index..index + 4];
    assert!(
        actual.iter().zip(expected).all(|(v, e)| v.abs_diff(e) <= 1) && actual[3] == 255,
        "pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
    );
    Ok(())
}

#[test]
fn link_colors_reach_each_resource_and_use_the_primitive_current_color() -> TestResult {
    for (href, full, half, tint) in [
        ("#other", [0, 128, 0], [128, 192, 128], [230, 242, 230]),
        ("", [255, 0, 0], [255, 128, 128], [255, 230, 230]),
    ] {
        let image = render(&format!(
            r#"
          <style>a:link{{color:green}}a:visited{{color:red}}</style>
          <a href="{href}"><svg width="15" height="5">
            <defs>
              <linearGradient id="g" x2="100%" y2="100%">
                <stop stop-color="white"/><stop offset="100%" stop-color="currentColor"/>
              </linearGradient>
              <filter id="f" x="0" y="0" width="1" height="1">
                <feFlood flood-color="currentColor" flood-opacity=".1"/>
              </filter>
              <filter id="l" x="0" y="0" width="1" height="1">
                <feDiffuseLighting lighting-color="currentColor" surfaceScale="4">
                  <fePointLight x="12.5" y="2.5" z="10"/>
                </feDiffuseLighting>
              </filter>
            </defs>
            <g style="color:blue">
              <rect width="5" height="5" fill="url(#g)"/>
              <rect x="5" width="5" height="5" filter="url(#f)"/>
              <rect x="10" width="5" height="5" filter="url(#l)"/>
            </g>
          </svg></a>"#
        ))?;
        sample(&image, 2, 2, half)?;
        sample(&image, 7, 2, tint)?;
        sample(&image, 12, 2, full)?;
    }
    Ok(())
}

#[test]
fn gradient_projects_before_nonuniform_stretch_and_clip() -> TestResult {
    let image = render(
        r#"<svg width="20" height="10">
        <clipPath id="cut"><rect x="10" width="10" height="10"/></clipPath>
        <linearGradient id="g" y2="1"><stop/><stop offset="1" stop-color="white"/></linearGradient>
        <rect style="fill:url(#g)" width="20" height="10" clip-path="url(#cut)"/>
    </svg>"#,
    )?;
    sample(&image, 9, 4, [255; 3])?;
    // (10.5 / 20 + 2.5 / 10) / 2 = 0.3875 in the original bounding box.
    sample(&image, 10, 2, [99; 3])?;
    sample(&image, 18, 7, [214; 3])
}

#[test]
fn gradient_stops_in_user_space_use_viewbox_and_linear_light() -> TestResult {
    let image = render(
        r#"<svg width="15" height="6" viewBox="0 0 30 12">
        <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="10" x2="20"
          color-interpolation="linearRGB"><stop/><stop offset=".5" stop-color="red"/>
          <stop offset="1" style="stop-color:white"/></linearGradient>
        <rect width="30" height="12" fill="url(#g)"/>
    </svg>"#,
    )?;
    sample(&image, 1, 1, [0; 3])?;
    sample(&image, 7, 1, [255, 0, 0])?;
    // 6.5 CSS pixels maps to x=13. The first segment contributes 60% linear red.
    sample(&image, 6, 1, [203, 0, 0])?;
    sample(&image, 12, 1, [255; 3])
}

#[test]
fn flood_replaces_the_source_and_intersects_filter_and_primitive_regions() -> TestResult {
    let image = render(
        r#"<svg width="80" height="10">
        <filter id="f" filterUnits="userSpaceOnUse" x="10" y="0" width="30" height="10">
          <feFlood x="20" y="0" width="40" height="10" style="flood-color:blue;flood-opacity:50%"/>
        </filter>
        <rect width="5" height="10" fill="red" filter="url(#f)"/>
    </svg>"#,
    )?;
    let reference = render(
        "<div style='margin-left:20px;width:20px;height:10px;background:rgba(0,0,255,.5)'></div>",
    )?;
    assert_eq!(image.rgba(), reference.rgba());
    Ok(())
}

#[test]
fn diffuse_uses_the_source_alpha_sobel_normal_and_point_light_height() -> TestResult {
    for (space, edge) in [("sRGB", 36), ("linearRGB", 105)] {
        let image = render(&format!(
            r#"<svg width="5" height="3">
            <filter id="d" color-interpolation-filters="{space}" filterUnits="userSpaceOnUse" x="0" y="0" width="5" height="3">
              <feDiffuseLighting surfaceScale="2" in="SourceAlpha">
                <fePointLight x="2.5" y="1.5" z="5"/>
              </feDiffuseLighting>
            </filter>
            <rect x="1" width="3" height="3" filter="url(#d)"/></svg>"#
        ))?;
        // At x=1.5 the normal is (-2,0,1) before normalization and
        // the light vector is (1,0,3), giving 1/sqrt(50) intensity.
        sample(&image, 1, 1, [edge; 3])?;
        sample(&image, 2, 1, [255; 3])?;
        sample(&image, 3, 1, [edge; 3])?;
        // A one-sided difference makes the outside surface face away.
        sample(&image, 0, 1, [0; 3])?;
    }
    Ok(())
}

#[test]
fn gradients_and_filters_resolve_in_their_own_shadow_tree() -> TestResult {
    let image = render(
        r#"<svg width="10" height="4">
        <linearGradient id="g"><stop stop-color="red"/></linearGradient>
        <filter id="f"><feFlood flood-color="red"/></filter>
    </svg><div><template shadowrootmode="closed">
      <svg style="display:block" width="10" height="4">
        <rect width="5" height="4" fill="url(#g)"/>
        <rect x="5" width="5" height="4" filter="url(#f)"/>
        <linearGradient id="g"><stop stop-color="green"/></linearGradient>
        <filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="blue"/></filter>
      </svg></template></div>"#,
    )?;
    sample(&image, 2, 5, [0, 128, 0])?;
    sample(&image, 7, 5, [0, 0, 255])
}

#[test]
fn unsupported_effects_are_counted_only_for_referenced_resources() -> TestResult {
    // `feDiffuseLighting` without a light source cannot be evaluated, so the
    // referencing rect is refused (never approximated) and counted once. The
    // radial gradient and the unused filter are fully supported.
    let page = render_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style>
    <svg width="20" height="10">
      <defs>
        <filter id="unused"><feGaussianBlur/></filter>
        <filter id="bad"><feFlood/><feDiffuseLighting/></filter>
        <radialGradient id="radial"><stop stop-color="red"/></radialGradient>
      </defs>
      <rect width="10" height="10" filter="url(#bad)"/>
      <rect x="10" width="10" height="10" fill="url(#radial)"/>
    </svg>"#,
        &RenderOptions::new(80.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 1);
    let image = ae_codec::decode_png(&page.png)?;
    // The refused filtered rect paints nothing; the radial-filled rect paints.
    sample(&image, 2, 5, [255, 255, 255])?;
    sample(&image, 15, 5, [255, 0, 0])?;
    Ok(())
}

#[test]
fn svg_var_fill_substitutes_custom_properties_and_active_mask_skips_unmasked_paint() -> TestResult {
    let var_image = render(
        r#"<div style="--accent: rgb(0, 128, 0)"><svg width="20" height="10">
          <rect width="20" height="10" fill="var(--accent)"/>
        </svg></div>"#,
    )?;
    sample(&var_image, 10, 5, [0, 128, 0])?;

    // Spec: CSS Masking 1 §7 — the white mask keeps the left half visible
    // and hides the right half.
    let masked = render_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style><body>
        <svg width="20" height="10">
          <mask id="cut"><rect width="10" height="10" fill="white"/></mask>
          <rect width="20" height="10" fill="rgb(255, 0, 0)" mask="url(#cut)"/>
        </svg>"#,
        &RenderOptions::new(80.0),
    )?;
    assert_eq!(masked.diagnostics.unsupported_svg_elements, 0);
    let masked_image = ae_codec::decode_png(&masked.png)?;
    sample(&masked_image, 5, 5, [255, 0, 0])?;
    sample(&masked_image, 15, 5, [255, 255, 255])?;
    Ok(())
}

#[test]
fn stroke_dasharray_splits_a_line_into_butt_capped_dashes() -> TestResult {
    let image = render(
        r#"<svg width="20" height="10">
        <line x1="0" y1="5" x2="20" y2="5" stroke="black" stroke-width="10"
              stroke-dasharray="4 6"/>
    </svg>"#,
    )?;
    let reference = render(
        "<div style='position:absolute;left:0;top:0;width:4px;height:10px;background:black'></div>\
         <div style='position:absolute;left:10px;top:0;width:4px;height:10px;background:black'></div>",
    )?;
    assert_eq!(image.rgba(), reference.rgba());
    Ok(())
}

#[test]
fn fe_offset_shifts_the_source_graphic_inside_the_filter_region() -> TestResult {
    let image = render(
        r#"<svg width="20" height="10">
        <filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="20" height="10">
          <feOffset dx="5" dy="0"/>
        </filter>
        <rect width="10" height="10" fill="red" filter="url(#f)"/>
    </svg>"#,
    )?;
    let reference =
        render("<div style='margin-left:5px;width:10px;height:10px;background:red'></div>")?;
    assert_eq!(image.rgba(), reference.rgba());
    Ok(())
}

#[test]
fn marker_end_places_oriented_content_at_the_last_vertex() -> TestResult {
    // A 4x4 user-unit marker at the line's end, auto-oriented along +x, with
    // refX/refY centering it on the vertex. markerUnits defaults to
    // strokeWidth = 2, so the marker viewport spans 8x8 device pixels.
    let image = render(
        r#"<svg width="40" height="10">
        <defs>
          <marker id="m" markerWidth="4" markerHeight="4" refX="2" refY="2" orient="auto">
            <rect width="4" height="4" fill="blue"/>
          </marker>
        </defs>
        <line x1="0" y1="5" x2="32" y2="5" stroke="none" stroke-width="2" marker-end="url(#m)"/>
    </svg>"#,
    )?;
    sample(&image, 30, 5, [0, 0, 255])?;
    sample(&image, 33, 3, [0, 0, 255])?;
    sample(&image, 20, 5, [255, 255, 255])?;
    Ok(())
}

#[test]
fn visibility_hidden_skips_painting_until_a_child_restores_it() -> TestResult {
    let image = render(
        r#"<svg width="20" height="10">
        <g visibility="hidden">
          <rect width="10" height="10" fill="red"/>
          <rect x="10" width="10" height="10" visibility="visible" fill="green"/>
        </g>
    </svg>"#,
    )?;
    sample(&image, 5, 5, [255, 255, 255])?;
    sample(&image, 15, 5, [0, 128, 0])?;
    Ok(())
}
