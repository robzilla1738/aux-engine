//! SVG 2 §§13–14 and Filter Effects 1 §§9.10 and 9.13.
//! Compare against independent channel values and plain CSS boxes.

use std::fmt::Write as _;

use ae_codec::Image;
use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn render(body: &str) -> TestResult<Image> {
    let mut options = RenderOptions::new(80.0);
    // A resource loader, so that `data:` images resolve.
    options.document_dir = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"));
    let page = render_html(
        &format!(
            "<!doctype html><style>body{{margin:0}} svg,a{{display:block}}</style><body>{body}"
        ),
        &options,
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
    // A colour matrix of the wrong size cannot be evaluated: the referencing
    // rect stays visible without its filter and is counted once. Lighting without a light
    // source outputs nothing, which is not a refusal. The radial gradient and
    // the unused filter are fully supported.
    let page = render_html(
        r#"<!doctype html><style>body{margin:0}svg{display:block}</style>
    <svg width="30" height="10">
      <defs>
        <filter id="unused"><feColorMatrix values="1 0"/></filter>
        <filter id="bad"><feFlood/><feColorMatrix values="1 0 0"/></filter>
        <filter id="dark"><feFlood/><feDiffuseLighting/></filter>
        <radialGradient id="radial"><stop stop-color="red"/></radialGradient>
      </defs>
      <rect width="10" height="10" filter="url(#bad)"/>
      <rect x="10" width="10" height="10" fill="url(#radial)"/>
      <rect x="20" width="10" height="10" filter="url(#dark)"/>
    </svg>"#,
        &RenderOptions::new(80.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 1);
    let image = ae_codec::decode_png(&page.png)?;
    sample(&image, 2, 5, [0, 0, 0])?;
    sample(&image, 15, 5, [255, 0, 0])?;
    sample(&image, 25, 5, [255, 255, 255])?;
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

/// A 1x1 opaque red PNG.
const RED_PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

#[test]
fn dash_lengths_far_below_a_pixel_keep_their_coverage() -> TestResult {
    for (dashes, offset) in [
        ("1e-300 1e-300", "0"),
        ("0.00001", "0"),
        ("0.00001 0.00001", "-1e300"),
        ("1e-9 1e-9 1e-9 1e-9", "1e300"),
    ] {
        let image = render(&format!(
            r#"<svg width="60" height="10">
            <path d="M0 5H60" stroke="black" stroke-width="10"
              stroke-dasharray="{dashes}" stroke-dashoffset="{offset}"/></svg>"#
        ))?;
        // As much ink as a solid line with half the alpha.
        for x in [5, 30, 55] {
            sample(&image, x, 5, [127, 127, 127])?;
        }
    }
    Ok(())
}

#[test]
fn zero_length_dashes_draw_their_caps() -> TestResult {
    let image = render(
        r#"<svg width="60" height="10">
        <path d="M5 5H55" stroke="green" stroke-width="10" stroke-linecap="square"
          stroke-dasharray="0 25"/></svg>"#,
    )?;
    for x in [2, 8, 27, 33] {
        sample(&image, x, 5, [0, 128, 0])?;
    }
    for x in [15, 20, 40, 45] {
        sample(&image, x, 5, [255, 255, 255])?;
    }
    Ok(())
}

#[test]
fn dashes_on_a_path_that_runs_far_outside_the_viewport_stay_in_phase() -> TestResult {
    let image = render(
        r#"<svg width="60" height="10">
        <path d="M-2000000000 5H2000000000" stroke="green" stroke-width="10"
          stroke-dasharray="10 10"/></svg>"#,
    )?;
    sample(&image, 5, 5, [0, 128, 0])?;
    sample(&image, 15, 5, [255, 255, 255])?;
    sample(&image, 45, 5, [0, 128, 0])
}

#[test]
fn dilating_by_more_than_the_region_fills_it() -> TestResult {
    // Large enough that a cost growing with the radius would not finish.
    let page = render_html(
        r#"<!doctype html><style>body{margin:0} svg{display:block}</style><body>
        <svg width="780" height="580">
        <filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="780" height="580">
          <feMorphology operator="dilate" radius="100000"/></filter>
        <rect x="20" y="20" width="4" height="4" fill="green" filter="url(#f)"/></svg>"#,
        &RenderOptions::new(800.0),
    )?;
    let image = ae_codec::decode_png(&page.png)?;
    for (x, y) in [(1, 1), (778, 1), (1, 578), (778, 578), (22, 22)] {
        sample(&image, x, y, [0, 128, 0])?;
    }
    Ok(())
}

#[test]
fn eroding_treats_the_outside_of_the_region_as_transparent() -> TestResult {
    let image = render(
        r#"<svg width="40" height="40">
        <filter id="f" filterUnits="userSpaceOnUse" x="10" y="10" width="20" height="20">
          <feMorphology operator="erode" radius="5"/></filter>
        <rect width="40" height="40" fill="green" filter="url(#f)"/></svg>"#,
    )?;
    sample(&image, 12, 20, [255, 255, 255])?;
    sample(&image, 20, 20, [0, 128, 0])
}

#[test]
fn a_filtered_group_filters_its_images_and_nested_filters() -> TestResult {
    let image = render(&format!(
        r#"<svg width="30" height="10">
        <filter id="swap" color-interpolation-filters="sRGB"><feColorMatrix
          values="0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0"/></filter>
        <filter id="same"><feOffset/></filter>
        <g filter="url(#swap)">
          <rect width="10" height="10" fill="red"/>
          <image x="10" width="10" height="10" href="{RED_PIXEL}"/>
          <rect x="20" width="10" height="10" fill="red" filter="url(#same)"/>
        </g></svg>"#
    ))?;
    for x in [5, 15, 25] {
        sample(&image, x, 5, [0, 0, 255])?;
    }
    Ok(())
}

#[test]
fn hidden_shapes_still_size_and_run_a_filter() -> TestResult {
    let image = render(
        r#"<svg width="40" height="10">
        <filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="green"/></filter>
        <rect width="10" height="10" fill="red" visibility="hidden" filter="url(#f)"/>
        <g filter="url(#f)"><rect x="20" width="10" height="10" style="visibility:hidden"/></g>
        </svg>"#,
    )?;
    sample(&image, 5, 5, [0, 128, 0])?;
    sample(&image, 15, 5, [255, 255, 255])?;
    sample(&image, 25, 5, [0, 128, 0])
}

#[test]
fn elements_with_nothing_to_draw_do_not_run_their_filter() -> TestResult {
    let image = render(
        r#"<svg width="40" height="10">
        <filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="40" height="10">
          <feFlood flood-color="green"/></filter>
        <rect x="5" width="0" height="0" filter="url(#f)"/>
        <circle cx="5" cy="5" r="0" filter="url(#f)"/>
        <ellipse cx="5" cy="5" rx="0" ry="4" filter="url(#f)"/>
        <path d="" filter="url(#f)"/>
        <path filter="url(#f)"/>
        <polygon points="" filter="url(#f)"/>
        <polyline points="" stroke="red" filter="url(#f)"/>
        <image width="10" height="0" href="missing.png" filter="url(#f)"/>
        </svg>"#,
    )?;
    sample(&image, 5, 5, [255, 255, 255])?;
    sample(&image, 35, 5, [255, 255, 255])
}

#[test]
fn an_invalid_filter_value_is_not_a_declaration() -> TestResult {
    let image = render(
        r#"<svg width="40" height="10">
        <filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="green"/></filter>
        <g style="filter: alpha(opacity=50)"><rect width="10" height="10" fill="blue"/></g>
        <g filter="alpha(opacity=50)"><rect x="10" width="10" height="10" fill="blue"/></g>
        <g style="filter: url(#f); filter: blur(2)"><rect x="20" width="10" height="10" fill="red"/></g>
        </svg>"#,
    )?;
    sample(&image, 5, 5, [0, 0, 255])?;
    sample(&image, 15, 5, [0, 0, 255])?;
    sample(&image, 25, 5, [0, 128, 0])
}

#[test]
fn css_filter_functions_apply_to_svg_groups() -> TestResult {
    let image = render(
        r#"<svg width="80" height="20" style="font-size:2px">
        <filter id="f" color-interpolation-filters="sRGB"><feColorMatrix
          values="0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0"/></filter>
        <g style="filter:invert(1)"><rect width="10" height="20" fill="red"/></g>
        <g filter="url(#f) opacity(0.5)"><rect x="10" width="10" height="20" fill="red"/></g>
        <g style="filter:drop-shadow(5em 0 0 green)"><rect x="20" width="10" height="20" fill="red"/></g>
        <g filter="blur(2px)"><rect x="60" y="-20" width="20" height="60"/></g>
        </svg>"#,
    )?;
    sample(&image, 5, 10, [0, 255, 255])?;
    sample(&image, 15, 10, [128, 128, 255])?;
    sample(&image, 25, 10, [255, 0, 0])?;
    sample(&image, 35, 10, [0, 128, 0])?;
    // The blurred edge falls off symmetrically around x = 60.
    let at = |x: u32| image.rgba()[usize::try_from(10 * image.width() + x).unwrap_or(0) * 4];
    assert_eq!(at(50), 255);
    assert!(at(57) > at(59) && at(59) > at(61) && at(61) > at(63));
    assert!(
        (120..=136).contains(&u8::midpoint(at(59), at(60))),
        "{}",
        at(59)
    );
    assert_eq!(at(70), 0);
    // Content above and below the viewport reaches the blur.
    let top = image.rgba()[70 * 4];
    assert_eq!(top, 0);
    Ok(())
}

#[test]
fn clip_and_mask_both_apply_after_the_filter() -> TestResult {
    let image = render(
        r#"<svg width="40" height="40">
        <filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="40" height="40">
          <feFlood flood-color="green"/></filter>
        <clipPath id="c"><rect width="40" height="20"/></clipPath>
        <mask id="m" maskContentUnits="objectBoundingBox" x="0" y="0" width="1" height="1">
          <rect width=".5" height="1" fill="white"/></mask>
        <rect width="40" height="40" filter="url(#f)" clip-path="url(#c)" mask="url(#m)"/>
        </svg>"#,
    )?;
    sample(&image, 10, 10, [0, 128, 0])?;
    sample(&image, 30, 10, [255, 255, 255])?;
    sample(&image, 10, 30, [255, 255, 255])
}

#[test]
fn circular_references_render_nothing() -> TestResult {
    let image = render(
        r##"<svg width="60" height="10">
        <use id="self" href="#self"/>
        <g id="outer"><rect width="10" height="10" fill="green"/><use x="10" href="#outer"/></g>
        <use id="a" href="#b"/><use id="b" href="#a"/>
        <marker id="m" markerWidth="4" markerHeight="4"><path d="M0 0H4" stroke="red"
          marker-start="url(#m)"/></marker>
        <mask id="k"><rect width="60" height="10" fill="white" mask="url(#k)"/></mask>
        <rect x="40" width="10" height="10" fill="green" mask="url(#k)"/>
        </svg>"##,
    )?;
    sample(&image, 5, 5, [0, 128, 0])?;
    sample(&image, 15, 5, [255, 255, 255])?;
    sample(&image, 45, 5, [0, 128, 0])
}

#[test]
fn use_applies_the_transform_and_effects_of_its_target() -> TestResult {
    let image = render(
        r##"<svg width="60" height="10">
        <defs><clipPath id="c"><rect width="5" height="10"/></clipPath>
        <g id="t" transform="translate(10)" clip-path="url(#c)">
          <rect width="10" height="10" fill="green"/></g></defs>
        <use href="#t" x="20"/></svg>"##,
    )?;
    sample(&image, 25, 5, [255, 255, 255])?;
    sample(&image, 32, 5, [0, 128, 0])?;
    sample(&image, 37, 5, [255, 255, 255])
}

#[test]
fn reference_expansion_shares_one_budget_across_the_document() -> TestResult {
    // Each level instantiates the previous one three times.
    let mut levels = String::from(r#"<rect id="l0" width="1" height="1"/>"#);
    for level in 1..40 {
        let below = level - 1;
        write!(
            levels,
            r##"<g id="l{level}"><use href="#l{below}"/><use href="#l{below}"/><use href="#l{below}"/></g>"##
        )?;
    }
    let page = render_html(
        &format!(
            r##"<!doctype html><svg width="10" height="10"><defs>{levels}</defs><use href="#l39"/></svg>
            <svg width="10" height="10"><use href="#l39"/></svg>"##
        ),
        &RenderOptions::new(80.0),
    )?;
    assert!(page.diagnostics.unsupported_svg_elements > 0);
    Ok(())
}

#[test]
fn a_long_chain_of_references_is_drawn_to_its_end() -> TestResult {
    let mut chain = String::from(r#"<rect id="u0" width="10" height="10" fill="green"/>"#);
    for link in 1..2000 {
        let before = link - 1;
        write!(chain, r##"<use id="u{link}" href="#u{before}"/>"##)?;
    }
    let image = render(&format!(
        r##"<svg width="10" height="10"><defs>{chain}</defs><use href="#u1999"/></svg>"##
    ))?;
    sample(&image, 5, 5, [0, 128, 0])
}

#[test]
fn css_transforms_place_svg_content_about_their_origin() -> TestResult {
    let image = render(
        r#"<style>
        .a{transform:translate(10px, 0)}
        .b{transform:rotate(180deg); transform-origin:25px 5px}
        .c{translate:10px; transform:translate(20px)}
        .d{transform:rotate(90deg); transform-box:fill-box; transform-origin:center}
        </style>
        <svg width="80" height="20">
          <rect class="a" width="10" height="10" fill="green" transform="translate(0 100)"/>
          <rect class="b" x="30" y="0" width="10" height="10" fill="green"/>
          <rect class="c" y="10" width="10" height="10" fill="green"/>
          <g class="d"><rect x="50" y="8" width="20" height="4" fill="green"/></g>
          <rect x="30" y="10" width="10" height="10" fill="green"
            transform="translate(10 0)" transform-origin="5 5"/>
        </svg>"#,
    )?;
    // The declaration overrides the attribute.
    sample(&image, 15, 5, [0, 128, 0])?;
    sample(&image, 5, 5, [255, 255, 255])?;
    // Rotated about (25, 5): [30, 40] lands on [10, 20].
    sample(&image, 12, 2, [0, 128, 0])?;
    sample(&image, 35, 5, [255, 255, 255])?;
    // `translate` composes before `transform`.
    sample(&image, 35, 15, [0, 128, 0])?;
    // The 20x4 bar stands upright about its own centre (60, 10).
    sample(&image, 60, 2, [0, 128, 0])?;
    sample(&image, 60, 18, [0, 128, 0])?;
    sample(&image, 52, 10, [255, 255, 255])?;
    sample(&image, 45, 15, [0, 128, 0])
}

#[test]
fn css_transforms_apply_inside_clip_paths_and_use_content() -> TestResult {
    let image = render(
        r##"<style>
        #r{transform:translate(10px)}
        #u{transform:scale(2); transform-origin:40px 0}
        #s{transform:translate(0, 10px)}
        </style>
        <svg width="80" height="20">
          <defs><rect id="q" width="10" height="10"/><rect id="s" width="10" height="10"/></defs>
          <clipPath id="c"><rect id="r" width="10" height="10"/></clipPath>
          <clipPath id="d"><use id="u" href="#q" x="40"/></clipPath>
          <rect width="30" height="10" fill="green" clip-path="url(#c)"/>
          <rect x="30" width="50" height="20" fill="green" clip-path="url(#d)"/>
          <use href="#s" x="20" fill="green"/>
        </svg>"##,
    )?;
    sample(&image, 15, 5, [0, 128, 0])?;
    sample(&image, 5, 5, [255, 255, 255])?;
    // The use is scaled about (40, 0) and then offset by its `x`: [40, 60].
    sample(&image, 58, 18, [0, 128, 0])?;
    sample(&image, 38, 5, [255, 255, 255])?;
    sample(&image, 65, 5, [255, 255, 255])?;
    sample(&image, 25, 15, [0, 128, 0])
}

#[test]
fn css_transforms_apply_in_standalone_svg_images() -> TestResult {
    let svg = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='40' height='10'%3E\
%3Cstyle%3Erect{transform:translate(10px)}%3C/style%3E\
%3Crect width='10' height='10' fill='green'/%3E\
%3Crect x='20' width='10' height='10' fill='green' style='transform:none' transform='translate(10)'/%3E\
%3C/svg%3E";
    let image = render(&format!(r#"<img src="{svg}" style="display:block">"#))?;
    sample(&image, 15, 5, [0, 128, 0])?;
    sample(&image, 5, 5, [255, 255, 255])
}

/// A 16x8 JPEG, red left and blue right as stored, with Exif orientation 6:
/// shown upright it is 8x16, red above blue.
const ROTATED_JPEG: &str = "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/4QAiRXhpZgAATU0AKgAAAAgAAQESAAMAAAABAAYAAAAAAAD/2wBDAAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQH/2wBDAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQH/wAARCAAIABADAREAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD8X6/ynP8Av4PyHr/1UD/zXz//2Q==";

#[test]
fn image_orientation_none_shows_the_stored_arrangement() -> TestResult {
    let image = render(&format!(
        r#"<div style="display:flex;align-items:flex-start;height:20px">
          <img src="{ROTATED_JPEG}">
          <img src="{ROTATED_JPEG}" style="image-orientation:none">
          <div style="image-orientation:none;width:16px;height:8px;
            background:url({ROTATED_JPEG}) no-repeat"></div>
        </div>
        <div style="image-orientation:none">
          <svg width="80" height="20">
            <image href="{ROTATED_JPEG}"/>
            <image x="20" href="{ROTATED_JPEG}" style="image-orientation:from-image"/>
          </svg>
        </div>
        <img style="display:block" src="data:image/svg+xml,%3Csvg
          xmlns='http://www.w3.org/2000/svg' width='16' height='8'%3E%3Cimage
          style='image-orientation:none' href='{ROTATED_JPEG}'/%3E%3C/svg%3E">"#
    ))?;
    let (red, blue, white) = ([254, 0, 0], [0, 0, 254], [255, 255, 255]);
    // The upright `<img>` is 8x16.
    sample(&image, 4, 4, red)?;
    sample(&image, 4, 12, blue)?;
    // `none` keeps the stored 16x8, which also sizes the box.
    for x in [8, 24] {
        sample(&image, x + 4, 4, red)?;
        sample(&image, x + 12, 4, blue)?;
        sample(&image, x + 4, 12, white)?;
    }
    // Inherited by SVG `<image>`, and overridden on one.
    sample(&image, 4, 24, red)?;
    sample(&image, 12, 24, blue)?;
    sample(&image, 24, 24, red)?;
    sample(&image, 24, 32, blue)?;
    // Inside a standalone SVG image.
    sample(&image, 4, 44, red)?;
    sample(&image, 12, 44, blue)
}

fn green_pixels(image: &Image) -> usize {
    image
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 16 && px[1].abs_diff(128) <= 16 && px[2] < 16)
        .count()
}

#[test]
fn text_is_transformed_clipped_masked_and_filtered_by_its_glyphs() -> TestResult {
    let svg = |content: &str| {
        render(&format!(
            r#"<svg width="80" height="40" font-size="30">
            <defs><filter id="same"><feOffset/></filter>
            <clipPath id="c"><text x="10" y="30">HH</text></clipPath>
            <mask id="m" mask-type="alpha"><text x="10" y="30">HH</text></mask>
            <linearGradient id="g"><stop stop-color="green"/></linearGradient>
            <text id="t" x="10" y="30">HH</text></defs>{content}</svg>"#
        ))
    };
    let expected = svg(r#"<text y="30" fill="green" transform="translate(10)">HH</text>"#)?;
    let green = green_pixels(&expected);
    assert!(green > 100, "{green}");
    for content in [
        r#"<text y="30" fill="green" style="transform:translate(10px)">HH</text>"#,
        r#"<rect width="80" height="40" fill="green" clip-path="url(#c)"/>"#,
        r#"<rect width="80" height="40" fill="green" mask="url(#m)"/>"#,
        r##"<use href="#t" fill="green" transform="translate(0)"/>"##,
    ] {
        assert_eq!(svg(content)?.rgba(), expected.rgba(), "{content}");
    }
    // A filter composites its own tile, which rounds edge pixels.
    for content in [
        r#"<g filter="url(#same)"><text x="10" y="30" fill="green">HH</text></g>"#,
        r#"<g filter="url(#same)"><text x="10" y="30" fill="url(#g)">HH</text></g>"#,
        r#"<g filter="url(#same)"><text y="30" fill="green"><tspan x="10">H</tspan><tspan>H</tspan></text></g>"#,
    ] {
        assert_eq!(green_pixels(&svg(content)?), green, "{content}");
    }
    // Each span keeps its own paint.
    let spans = svg(
        r#"<g filter="url(#same)"><text x="10" y="30" fill="green">H<tspan fill="red">H</tspan></text></g>"#,
    )?;
    assert!(
        green_pixels(&spans) > 40 && green_pixels(&spans) < green,
        "{green}"
    );
    Ok(())
}

#[test]
fn luminance_masks_weigh_images_and_auto_image_sizes_reach_filters() -> TestResult {
    let image = render(&format!(
        r#"<svg width="40" height="20">
        <filter id="swap" color-interpolation-filters="sRGB"><feColorMatrix
          values="0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0"/></filter>
        <mask id="m"><image width="10" height="10" href="{RED_PIXEL}"/>
          <rect x="5" width="5" height="10" fill="white"/></mask>
        <rect width="10" height="10" fill="green" mask="url(#m)"/>
        <g filter="url(#swap)"><image x="20" href="{RED_PIXEL}"/></g>
        <g filter="url(#swap)"><image x="30" width="8" href="{RED_PIXEL}"/></g>
        </svg>
        <img style="display:block" src="data:image/svg+xml,%3Csvg
          xmlns='http://www.w3.org/2000/svg' width='20' height='10'%3E%3Cfilter id='f'
          %3E%3CfeOffset dx='1'/%3E%3C/filter%3E%3Cimage filter='url(%23f)'
          width='10' href='{RED_PIXEL}'/%3E%3C/svg%3E">"#
    ))?;
    // Red has a luminance of 0.2126; white of 1.
    sample(&image, 2, 5, [201, 228, 201])?;
    sample(&image, 7, 5, [0, 128, 0])?;
    sample(&image, 20, 0, [0, 0, 255])?;
    sample(&image, 22, 2, [255, 255, 255])?;
    sample(&image, 37, 7, [0, 0, 255])?;
    sample(&image, 39, 9, [255, 255, 255])?;
    sample(&image, 5, 25, [255, 0, 0])
}

#[test]
fn fe_image_draws_image_and_element_references() -> TestResult {
    let image = render(&format!(
        r##"<svg width="80" height="20">
        <defs><rect id="g" width="5" height="5" fill="green"/></defs>
        <filter id="element" filterUnits="userSpaceOnUse" x="10" y="0" width="20" height="10">
          <feImage href="#g"/></filter>
        <filter id="picture" x="0" y="0" width="1" height="1"
          color-interpolation-filters="sRGB">
          <feImage href="{RED_PIXEL}" preserveAspectRatio="none"/>
          <feColorMatrix values="0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0"/></filter>
        <filter id="self" x="0" y="0" width="1" height="1"><feImage href="#r"/></filter>
        <rect width="10" height="10" filter="url(#element)"/>
        <rect x="40" width="10" height="10" filter="url(#picture)"/>
        <rect id="r" x="60" width="10" height="10" fill="red" filter="url(#self)"/>
        </svg>"##
    ))?;
    // The referenced element is placed at the subregion's origin.
    sample(&image, 12, 2, [0, 128, 0])?;
    sample(&image, 2, 2, [255, 255, 255])?;
    sample(&image, 17, 2, [255, 255, 255])?;
    sample(&image, 45, 5, [0, 0, 255])?;
    sample(&image, 52, 5, [255, 255, 255])?;
    sample(&image, 65, 5, [255, 255, 255])
}

/// Chrome finishes 2000 nested effect groups and 300 nested masks.
#[test]
fn deeply_nested_effects_and_masks_are_drawn() -> TestResult {
    let nested = |open: &str, defs: &str, depth: usize| {
        format!(
            r#"<svg width="40" height="40">{defs}{}<rect x="10" y="10" width="10" height="10"
              fill="green"/>{}</svg>"#,
            open.repeat(depth),
            "</g>".repeat(depth)
        )
    };
    let mut masks =
        String::from(r#"<mask id="m0"><rect width="40" height="40" fill="white"/></mask>"#);
    for level in 1..300 {
        let below = level - 1;
        write!(
            masks,
            r#"<mask id="m{level}"><rect width="40" height="40" fill="white" mask="url(#m{below})"/></mask>"#
        )?;
    }
    for body in [
        nested("<g>", "", 2000),
        nested(
            r#"<g filter="url(#f)">"#,
            r#"<filter id="f" x="0" y="0" width="1" height="1"><feOffset/></filter>"#,
            2000,
        ),
        nested(
            r#"<g clip-path="url(#c)">"#,
            r#"<clipPath id="c"><circle cx="15" cy="15" r="15"/></clipPath>"#,
            2000,
        ),
        format!(
            r#"<svg width="40" height="40">{masks}<rect x="10" y="10" width="10" height="10"
              fill="green" mask="url(#m299)"/></svg>"#
        ),
    ] {
        let image = render(&body)?;
        sample(&image, 15, 15, [0, 128, 0])?;
        sample(&image, 30, 30, [255, 255, 255])?;
    }
    Ok(())
}

#[test]
fn the_outermost_svg_transforms_its_box_once() -> TestResult {
    let image = render(
        r#"<svg width="40" height="20" style="transform:translate(10px)">
        <rect width="10" height="10" fill="green"/></svg>"#,
    )?;
    sample(&image, 15, 5, [0, 128, 0])?;
    sample(&image, 5, 5, [255, 255, 255])?;
    sample(&image, 25, 5, [255, 255, 255])
}

#[test]
fn filters_run_at_the_resolution_they_are_shown_at() -> TestResult {
    let mut options = RenderOptions::new(40.0);
    options.device_scale = 2.0;
    let page = render_html(
        r#"<!doctype html><style>body{margin:0} svg{display:block}</style>
        <svg width="40" height="20"><filter id="f"><feOffset/></filter>
        <rect x="10.5" width="10" height="20" fill="green" filter="url(#f)"/></svg>"#,
        &options,
    )?;
    let image = ae_codec::decode_png(&page.png)?;
    // The edge at 10.5 px falls between two device pixels.
    sample(&image, 20, 10, [255, 255, 255])?;
    sample(&image, 21, 10, [0, 128, 0])
}

#[test]
fn every_filtered_card_of_a_long_document_is_drawn() -> TestResult {
    // Together the cards cover 16.8 million pixels.
    let mut cards = String::new();
    for _ in 0..139 {
        cards.push_str(r#"<rect width="400" height="300" fill="red" filter="url(#f)"/>"#);
    }
    let page = render_html(
        &format!(
            r#"<!doctype html><style>body{{margin:0}} svg{{display:block}}</style>
            <svg width="400" height="300"><filter id="f" x="0" y="0" width="1" height="1">
            <feOffset/></filter>{cards}
            <rect width="400" height="300" fill="green" filter="url(#f)"/></svg>"#
        ),
        &RenderOptions::new(400.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
    sample(&ae_codec::decode_png(&page.png)?, 200, 150, [0, 128, 0])
}

#[test]
fn element_opacity_applies_to_the_filter_result() -> TestResult {
    let image = render(
        r#"<svg width="40" height="10">
        <filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="black"/></filter>
        <rect width="10" height="10" opacity="0.5" filter="url(#f)"/>
        <g style="opacity:0.5" filter="url(#f)"><rect x="20" width="10" height="10"/></g>
        </svg>"#,
    )?;
    sample(&image, 5, 5, [128, 128, 128])?;
    sample(&image, 25, 5, [128, 128, 128])
}

#[test]
fn a_figma_style_frame_clips_its_shapes_and_text() -> TestResult {
    let image = render(
        r##"<svg width="80" height="40" viewBox="0 0 80 40" fill="none">
        <g clip-path="url(#clip0_1_2)">
          <rect width="80" height="40" fill="white"/>
          <rect x="4" y="4" width="100" height="10" rx="2" fill="#008000"/>
          <text fill="black" xml:space="preserve" style="white-space: pre" font-size="12"
            letter-spacing="0em"><tspan x="4" y="30">Label</tspan></text>
          <g filter="url(#filter0_d)"><rect x="60" y="20" width="10" height="10" fill="#008000"/></g>
        </g>
        <defs><clipPath id="clip0_1_2"><rect width="80" height="40" fill="white"/></clipPath>
          <filter id="filter0_d" x="56" y="16" width="18" height="18" filterUnits="userSpaceOnUse"
            color-interpolation-filters="sRGB">
            <feFlood flood-opacity="0" result="BackgroundImageFix"/>
            <feColorMatrix in="SourceAlpha" type="matrix"
              values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 127 0" result="hardAlpha"/>
            <feOffset dy="2"/><feGaussianBlur stdDeviation="2"/>
            <feComposite in2="hardAlpha" operator="out"/>
            <feColorMatrix type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0.25 0"/>
            <feBlend mode="normal" in2="BackgroundImageFix" result="effect1_dropShadow"/>
            <feBlend mode="normal" in="SourceGraphic" in2="effect1_dropShadow" result="shape"/>
          </filter></defs>
        </svg>"##,
    )?;
    sample(&image, 40, 8, [0, 128, 0])?;
    sample(&image, 65, 25, [0, 128, 0])?;
    let dark = (20..36)
        .flat_map(|y| (2..40).map(move |x| (x, y)))
        .filter(|&(x, y)| image.rgba()[usize::try_from((y * 80 + x) * 4).unwrap_or(0)] < 80)
        .count();
    assert!(dark > 30, "the label is drawn: {dark}");
    Ok(())
}

#[test]
fn a_missing_clip_or_mask_reference_leaves_the_group_drawn() -> TestResult {
    let image = render(
        r#"<svg width="40" height="20">
        <g clip-path="url(#none)"><rect width="10" height="10" fill="green"/>
          <text x="0" y="18" font-size="8">a</text></g>
        <g mask="url(#none)"><rect x="20" width="10" height="10" fill="green"/></g>
        <g filter="url(#none)"><rect x="30" width="10" height="10" fill="green"/></g>
        </svg>"#,
    )?;
    sample(&image, 5, 5, [0, 128, 0])?;
    sample(&image, 25, 5, [0, 128, 0])?;
    sample(&image, 35, 5, [0, 128, 0])
}

#[test]
fn thousands_of_dashes_draw_in_pieces() -> TestResult {
    let mut grid = String::new();
    for line in 0..400 {
        write!(grid, "M0 {}H1000", line * 2)?;
    }
    for body in [
        format!(
            r#"<svg width="1000" height="800"><path d="{grid}" stroke="green"
              stroke-width="2" stroke-linecap="round" stroke-dasharray="0 4"/></svg>"#
        ),
        r#"<svg width="600000" height="800"><path d="M0 1H600000" stroke="green"
          stroke-width="2" stroke-dasharray="1 1"/></svg>"#
            .to_owned(),
    ] {
        let image = render(&body)?;
        // Both drawings cover the second row, half of it inked.
        let inked = (0..64_u32)
            .filter(|&x| image.rgba()[usize::try_from((80 + x) * 4).unwrap_or(0)] < 200)
            .count();
        assert!(inked >= 16, "{inked}");
    }
    Ok(())
}

#[test]
fn a_translucent_dashed_stroke_cut_into_pieces_paints_once() -> TestResult {
    // Enough lines for several pieces, each crossing the same vertical line.
    let mut grid = String::from("M40 0V100");
    for line in 0..100 {
        write!(grid, "M0 {line}.5H8000")?;
    }
    let image = render(&format!(
        r#"<svg width="8000" height="100"><path d="{grid}" stroke="black" stroke-opacity="0.5"
          stroke-width="1" stroke-dasharray="100 1"/></svg>"#
    ))?;
    for y in [0, 50, 99] {
        sample(&image, 40, y, [127, 127, 127])?;
        sample(&image, 3, y, [127, 127, 127])?;
    }
    Ok(())
}

#[test]
fn output_past_the_budget_is_left_out_without_failing_the_page() -> TestResult {
    let dashes = "1 1 ".repeat(1000);
    let stops = r#"<stop offset="0.5" stop-color="green"/>"#.repeat(3000);
    let mut uses = String::new();
    for index in 0..20_000 {
        write!(uses, r##"<use href="#l" y="{}"/>"##, index % 40)?;
    }
    let mut points = String::from("M0 0");
    for index in 0..4000 {
        write!(points, "L{} {}", index % 80, index % 40)?;
    }
    for shape in [
        r#"<path d="M0 0H80" stroke="green" stroke-dasharray="1 1"/>"#.to_owned(),
        format!(r#"<path d="M0 0H80" stroke="green" stroke-dasharray="{dashes}"/>"#),
        format!(r#"<path d="{points}" stroke="green" fill="none"/>"#),
        format!(
            r#"<linearGradient id="g">{stops}</linearGradient><rect width="80" height="1" fill="url(#g)"/>"#
        ),
    ] {
        let page = render_html(
            &format!(
                r#"<!doctype html><svg width="80" height="40"><defs><g id="l">{shape}</g></defs>{uses}
                <rect width="10" height="10" fill="red"/></svg>"#
            ),
            &RenderOptions::new(80.0),
        )?;
        assert_eq!(ae_codec::decode_png(&page.png)?.width(), 80);
    }
    // A curve too long to flatten is left out; the rest of the page draws.
    let page = render_html(
        r#"<!doctype html><style>body{margin:0}</style><svg width="40" height="10">
        <path d="M0 0C1e12 1e12 -1e12 1e12 0 0Z"/>
        <rect x="20" width="10" height="10" fill="green"/></svg>"#,
        &RenderOptions::new(40.0),
    )?;
    sample(&ae_codec::decode_png(&page.png)?, 25, 5, [0, 128, 0])
}

#[test]
fn a_filter_too_costly_for_its_area_runs_at_lower_resolution() -> TestResult {
    // Sixteen chained 64x64 kernels over 480,000 pixels.
    let kernel = "1 ".repeat(4096);
    let chain = format!(r#"<feConvolveMatrix order="64" kernelMatrix="{kernel}"/>"#).repeat(16);
    let page = render_html(
        &format!(
            r#"<!doctype html><style>body{{margin:0}} svg{{display:block}}</style>
            <svg width="800" height="600"><filter id="f" x="0" y="0" width="1" height="1">{chain}
            </filter><rect width="800" height="600" fill="green" filter="url(#f)"/></svg>"#
        ),
        &RenderOptions::new(800.0),
    )?;
    assert_eq!(page.diagnostics.unsupported_svg_elements, 0);
    let image = ae_codec::decode_png(&page.png)?;
    let centre = usize::try_from((300 * image.width() + 400) * 4)?;
    // Drawn, not left blank.
    assert!(
        image.rgba()[centre] < 200,
        "{:?}",
        &image.rgba()[centre..centre + 4]
    );
    Ok(())
}

#[test]
fn a_tall_filter_has_no_seams_between_its_strips() -> TestResult {
    let mut options = RenderOptions::new(40.0);
    options.viewport_height = 3000.0;
    let page = render_html(
        r#"<!doctype html><style>body{margin:0} svg{display:block}</style>
        <svg width="40" height="3000"><filter id="f" filterUnits="userSpaceOnUse"
          x="0" y="0" width="40" height="3000" color-interpolation-filters="sRGB">
          <feGaussianBlur stdDeviation="0 6"/></filter>
        <g filter="url(#f)"><rect y="1024" width="40" height="1024"/>
          <rect width="40" height="1" fill="none"/></g></svg>"#,
        &options,
    )?;
    let image = ae_codec::decode_png(&page.png)?;
    let at = |y: u32| image.rgba()[usize::try_from((y * 40 + 20) * 4).unwrap_or(0)];
    // Each edge falls off the same way on both sides, whatever strip it is in.
    for distance in 0..12 {
        let (above, below) = (at(1023 - distance), at(1024 + distance));
        assert!(
            (i16::from(above) + i16::from(below) - 255).abs() <= 2,
            "{distance}: {above} {below}"
        );
        assert!(at(2047 - distance).abs_diff(below) <= 2, "{distance}");
    }
    assert_eq!((at(1536), at(500)), (0, 255));
    Ok(())
}

#[test]
fn an_illustrator_style_export_draws_every_layer() -> TestResult {
    let image = render(
        r##"<svg version="1.1" id="Layer_1" xmlns="http://www.w3.org/2000/svg"
          xmlns:xlink="http://www.w3.org/1999/xlink" x="0px" y="0px" width="80px" height="40px"
          viewBox="0 0 80 40" style="enable-background:new 0 0 80 40;" xml:space="preserve">
        <style type="text/css">
          .st0{clip-path:url(#SVGID_2_);} .st1{fill:url(#SVGID_3_);} .st2{opacity:0.5;fill:#000000;}
          .st3{filter:url(#Adobe_OpacityMaskFilter);fill:#FFFFFF;} .st4{mask:url(#SVGID_4_);fill:#008000;}
          .st5{font-family:sans-serif;font-size:10px;}
        </style>
        <g>
          <defs><rect id="SVGID_1_" x="0" y="0" width="40" height="20"/></defs>
          <clipPath id="SVGID_2_"><use xlink:href="#SVGID_1_" style="overflow:visible;"/></clipPath>
          <g class="st0"><linearGradient id="SVGID_3_" gradientUnits="userSpaceOnUse" x1="0" y1="0"
              x2="80" y2="0"><stop offset="0" style="stop-color:#008000"/>
              <stop offset="1" style="stop-color:#008000"/></linearGradient>
            <rect class="st1" width="80" height="40"/>
            <text transform="matrix(1 0 0 1 2 12)" class="st5">Aa</text></g>
        </g>
        <rect x="50" y="0" class="st2" width="10" height="10"/>
        <filter id="Adobe_OpacityMaskFilter" filterUnits="userSpaceOnUse" x="40" y="20" width="20" height="20">
          <feColorMatrix type="matrix" values="1 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 1 0"/></filter>
        <mask maskUnits="userSpaceOnUse" x="40" y="20" width="20" height="20" id="SVGID_4_">
          <rect x="40" y="20" width="20" height="20" class="st3"/></mask>
        <rect x="40" y="20" class="st4" width="20" height="20"/>
        </svg>"##,
    )?;
    sample(&image, 30, 18, [0, 128, 0])?;
    sample(&image, 45, 18, [255, 255, 255])?;
    sample(&image, 55, 5, [128, 128, 128])?;
    sample(&image, 50, 30, [0, 128, 0])?;
    let ink = (4..13)
        .flat_map(|y| (2..16).map(move |x| (x, y)))
        .filter(|&(x, y)| image.rgba()[usize::try_from((y * 80 + x) * 4 + 1).unwrap_or(0)] < 80)
        .count();
    assert!(ink > 8, "the label is drawn: {ink}");
    Ok(())
}

#[test]
fn a_d3_style_chart_draws_its_axes_grid_labels_and_series() -> TestResult {
    let mut series = String::from("M0,30");
    for x in 1..=600 {
        write!(series, "L{},{}", f64::from(x) / 10.0, 30 - x % 2)?;
    }
    let image = render(&format!(
        r#"<svg width="80" height="40" viewBox="0 0 80 40" fill="none" font-size="10"
          font-family="sans-serif" text-anchor="middle">
        <clipPath id="plot"><rect width="60" height="32"/></clipPath>
        <g transform="translate(16,2)">
          <g class="x axis" transform="translate(0,32)"><path class="domain" stroke="currentColor"
              d="M0.5,4V0.5H60.5V4"/></g>
          <g class="grid" stroke="black" stroke-opacity="0.2" stroke-dasharray="2,2">
            <line x2="60" y1="10.5" y2="10.5"/></g>
          <g clip-path="url(#plot)">
            <path fill="none" stroke="green" stroke-width="3" stroke-linejoin="round" d="{series}"/>
            <path fill="steelblue" d="M70,0h8v8h-8z"/>
          </g>
          <text transform="translate(-8,16) rotate(-90)" fill="black">kg</text>
        </g></svg>"#
    ))?;
    sample(&image, 40, 32, [0, 128, 0])?;
    // The domain line, the grid dash, and the clipped bar.
    sample(&image, 40, 34, [0, 0, 0])?;
    sample(&image, 16, 12, [204, 204, 204])?;
    sample(&image, 19, 12, [255, 255, 255])?;
    let ink = (8..30)
        .flat_map(|y| (0..14).map(move |x| (x, y)))
        .filter(|&(x, y)| image.rgba()[usize::try_from((y * 80 + x) * 4 + 1).unwrap_or(0)] < 128)
        .count();
    assert!(ink > 8, "the rotated label is drawn: {ink}");
    Ok(())
}

#[test]
fn smil_set_applies_at_time_zero() -> TestResult {
    let image = render(
        r#"<svg width="20" height="10">
        <rect width="20" height="10" fill="red">
          <set attributeName="fill" to="green"/>
        </rect>
    </svg>"#,
    )?;
    sample(&image, 10, 5, [0, 128, 0])
}

#[test]
fn smil_frozen_animate_holds_the_final_value() -> TestResult {
    // The animation began one second before the timeline origin and froze, so
    // every sample sees the final value whatever the current frame time is.
    let image = render(
        r#"<svg width="30" height="10">
        <rect y="0" width="10" height="10" fill="red">
          <animate attributeName="x" begin="-1s" dur="1s" from="0" to="20" fill="freeze"/>
        </rect>
    </svg>"#,
    )?;
    sample(&image, 25, 5, [255, 0, 0])?;
    sample(&image, 5, 5, [255, 255, 255])
}

#[test]
fn smil_frozen_animate_transform_translates_the_shape() -> TestResult {
    let image = render(
        r#"<svg width="30" height="10">
        <rect width="10" height="10" fill="blue">
          <animateTransform attributeName="transform" type="translate"
            begin="-2s" dur="1s" from="0 0" to="20 0" fill="freeze"/>
        </rect>
    </svg>"#,
    )?;
    sample(&image, 25, 5, [0, 0, 255])?;
    sample(&image, 5, 5, [255, 255, 255])
}

#[test]
fn smil_syncbase_begin_waits_for_the_other_animation() -> TestResult {
    // `b` begins at `a.end` (= 1s). Both froze before the origin, so the
    // second animation's final value wins on the shared attribute.
    let image = render(
        r#"<svg width="30" height="10">
        <rect width="10" height="10" fill="red">
          <animate id="a" attributeName="fill" begin="-3s" dur="1s" to="blue" fill="freeze"/>
          <animate begin="a.end" attributeName="fill" dur="1s" to="green" fill="freeze"/>
        </rect>
    </svg>"#,
    )?;
    sample(&image, 5, 5, [0, 128, 0])
}

#[test]
fn filtered_svg_group_projects_through_a_3d_transform() -> TestResult {
    let image = render(
        r#"<svg width="40" height="20"
          style="transform: perspective(200px) rotateY(20deg); transform-origin: 20px 10px">
        <filter id="f" x="0" y="0" width="1" height="1">
          <feFlood flood-color="green"/>
        </filter>
        <g filter="url(#f)"><rect width="40" height="20" fill="red"/></g>
    </svg>"#,
    )?;
    let mut green = 0_u32;
    let mut red = 0_u32;
    for px in image.rgba().as_chunks::<4>().0 {
        let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
        if g > r + 40 && g > b + 40 {
            green += 1;
        }
        if r > g + 40 && r > b + 40 {
            red += 1;
        }
    }
    assert!(
        green > 100,
        "the filtered green group must be projected: {green}"
    );
    assert_eq!(
        red, 0,
        "the red source must be replaced by the flood filter"
    );
    Ok(())
}
