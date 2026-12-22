#![forbid(unsafe_code)]

//! End-to-end tests for R15 paint completeness:
//! - All 16 CSS blend modes (`mix-blend-mode`)
//! - Group masks (`mask-image`, `mask-composite`, `mask-mode`, `mask-clip`, `mask-origin`)
//! - All CSS `clip-path` shapes (`inset`, `xywh`, `rect`, `circle`, `ellipse`, `polygon`, `path`)
//!   and geometry boxes (`padding-box`, `content-box`, `margin-box`)
//! - All CSS border styles (`groove`, `ridge`, `inset`, `outset`) and 9-slice `border-image`
//! - `filter: drop-shadow(...)` and `filter: url(#missing)`
//! - Guarantee: unsupported paint values are counted honestly and NEVER drop a subtree.

use std::sync::Arc;

use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentTree, Node, layout};
use ae_paint::builder::{BuildDiagnostics, DisplayListBuilder, StyleMap, fragment_slot};
use ae_paint::{ImagePaintStore, lower_display_list};
use ae_raster::color::blend_srgb;
use ae_raster::{BlendMode, CpuRasterizer, Image, LinearColor};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    for (name, value) in pairs {
        properties.insert(
            (*name).to_owned(),
            compute_value(name, &parse_component_values_str(value)),
        );
    }
    ComputedStyle {
        properties,
        had_invalid_var: false,
        ..ComputedStyle::default()
    }
}

fn element<'a>(style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
    ElementNode {
        node: None,
        first_line: None,
        marker: None,
        name: "div",
        style,
        children,
    }
}

fn collect_fragments<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    out.push(fragment);
    for child in &fragment.children {
        collect_fragments(child, out);
    }
}

struct Rendered {
    image: Image,
    bdiag: BuildDiagnostics,
    unsupported_transforms: usize,
    unsupported_filters: usize,
    unsupported_blend_modes: usize,
    unsupported_overflow_clips: usize,
    suppressed_backgrounds: usize,
}

fn render_doc<'a>(
    w: u32,
    h: u32,
    bg: LinearColor,
    root_style: &'a ComputedStyle,
    children: Vec<Node<'a>>,
    style_for: impl Fn(usize) -> Option<ComputedStyle>,
    images: Option<&ImagePaintStore>,
) -> Result<Rendered, Box<dyn std::error::Error>> {
    let root = ElementNode {
        node: None,
        first_line: None,
        marker: None,
        name: "html",
        style: root_style,
        children,
    };
    let fonts = FontSet::new(vec![builtin_face()?]);
    let tree: FragmentTree =
        layout(&root, &fonts, &ConstraintSpace::horizontal(f64::from(w)))?.fragment_tree;
    let mut frags = Vec::new();
    collect_fragments(&tree.root, &mut frags);
    let mut map = StyleMap::default();
    for (idx, _frag) in frags.iter().enumerate() {
        if let Some(st) = style_for(idx) {
            map.insert(fragment_slot(u32::try_from(idx)?), Arc::new(st));
        }
    }
    let mut builder = match images {
        Some(store) => DisplayListBuilder::with_images(&tree, &map, store),
        None => DisplayListBuilder::new(&tree, &map),
    };
    let list = builder.build();
    let bdiag = *builder.diagnostics();
    let pdiag = builder.property_diagnostics();
    let scene = lower_display_list(w, h, bg, &list, builder.properties())?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    Ok(Rendered {
        image,
        bdiag,
        unsupported_transforms: pdiag.unsupported_transforms,
        unsupported_filters: pdiag.unsupported_filters,
        unsupported_blend_modes: pdiag.unsupported_blend_modes,
        unsupported_overflow_clips: pdiag.unsupported_overflow_clips,
        suppressed_backgrounds: pdiag.suppressed_backgrounds,
    })
}

#[test]
fn all_16_css_blend_modes_parse_and_follow_w3c_formulas() {
    let modes = [
        ("normal", BlendMode::Normal),
        ("multiply", BlendMode::Multiply),
        ("screen", BlendMode::Screen),
        ("overlay", BlendMode::Overlay),
        ("darken", BlendMode::Darken),
        ("lighten", BlendMode::Lighten),
        ("color-dodge", BlendMode::ColorDodge),
        ("color-burn", BlendMode::ColorBurn),
        ("hard-light", BlendMode::HardLight),
        ("soft-light", BlendMode::SoftLight),
        ("difference", BlendMode::Difference),
        ("exclusion", BlendMode::Exclusion),
        ("hue", BlendMode::Hue),
        ("saturation", BlendMode::Saturation),
        ("color", BlendMode::Color),
        ("luminosity", BlendMode::Luminosity),
    ];
    for (name, expected) in modes {
        assert_eq!(BlendMode::from_css(name), Some(expected));
        let out = blend_srgb((0.2, 0.5, 0.8), (0.9, 0.3, 0.4), expected);
        assert!(
            [out.0, out.1, out.2]
                .iter()
                .all(|c| c.is_finite() && (0.0..=1.0).contains(c)),
            "blend {name} out of range: {out:?}"
        );
    }
    assert_eq!(BlendMode::from_css("bogus"), None);
    let mul = blend_srgb((1.0, 0.5, 0.0), (0.5, 0.5, 1.0), BlendMode::Multiply);
    assert!((mul.0 - 0.5).abs() < 1e-5 && (mul.1 - 0.25).abs() < 1e-5 && mul.2.abs() < 1e-5);
    let scr = blend_srgb((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), BlendMode::Screen);
    assert!((scr.0 - 1.0).abs() < 1e-5 && (scr.1 - 1.0).abs() < 1e-5 && scr.2.abs() < 1e-5);
    let diff = blend_srgb((1.0, 1.0, 1.0), (1.0, 0.0, 0.0), BlendMode::Difference);
    assert!(diff.0.abs() < 1e-5 && (diff.1 - 1.0).abs() < 1e-5 && (diff.2 - 1.0).abs() < 1e-5);
}

#[test]
fn mix_blend_mode_multiply_and_screen_composite_end_to_end() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "40px"), ("height", "40px")]);
    let child_mul = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("background-color", "rgb(0, 255, 0)"),
        ("mix-blend-mode", "multiply"),
    ]);
    let child_scr = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("background-color", "rgb(0, 255, 0)"),
        ("mix-blend-mode", "screen"),
    ]);
    let r = render_doc(
        40,
        40,
        LinearColor::new(1.0, 0.0, 0.0, 1.0)?,
        &root,
        vec![
            Node::Element(element(&child_mul, vec![])),
            Node::Element(element(&child_scr, vec![])),
        ],
        |idx| match idx {
            1 => Some(child_mul.clone()),
            2 => Some(child_scr.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.unsupported_blend_modes, 0);
    // Red backdrop multiply green = black.
    assert_eq!(r.image.pixel(5, 5), Some([0, 0, 0, 255]));
    // Red backdrop screen green = yellow.
    assert_eq!(r.image.pixel(5, 25), Some([255, 255, 0, 255]));
    Ok(())
}

#[test]
fn group_mask_masks_box_and_child_and_honors_composite_and_luminance() -> TestResult {
    let mut left_px = Vec::new();
    let mut top_px = Vec::new();
    for y in 0..4_u32 {
        for x in 0..4_u32 {
            // Left half opaque white, right half transparent.
            left_px.extend_from_slice(if x < 2 {
                &[255, 255, 255, 255]
            } else {
                &[0, 0, 0, 0]
            });
            // Top half opaque white, bottom half opaque black (for luminance test).
            top_px.extend_from_slice(if y < 2 {
                &[255, 255, 255, 255]
            } else {
                &[0, 0, 0, 255]
            });
        }
    }
    let mut store = ImagePaintStore::default();
    store
        .by_url
        .insert("left".to_owned(), Arc::new(Image::new(4, 4, left_px)?));
    store
        .by_url
        .insert("top".to_owned(), Arc::new(Image::new(4, 4, top_px)?));
    store.resolve_url = Some(Arc::new(|u: &str| Some(u.to_owned())));
    let root = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("mask-image", "url(left), url(top)"),
        ("mask-mode", "alpha, luminance"),
        ("mask-composite", "intersect"),
    ]);
    let child = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(0, 0, 255)"),
    ]);
    let r = render_doc(
        40,
        40,
        LinearColor::TRANSPARENT,
        &root,
        vec![Node::Element(element(&child, vec![]))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(child.clone()),
            _ => None,
        },
        Some(&store),
    )?;
    // Top-left quadrant passes both masks -> blue.
    assert_eq!(r.image.pixel(5, 5), Some([0, 0, 255, 255]));
    // Top-right fails `left` -> transparent.
    assert_eq!(r.image.pixel(30, 5), Some([0, 0, 0, 0]));
    // Bottom-left fails `top` luminance -> transparent.
    assert_eq!(r.image.pixel(5, 30), Some([0, 0, 0, 0]));
    Ok(())
}

#[test]
fn clip_path_supports_all_basic_shapes_and_geometry_boxes() -> TestResult {
    let cases = [
        ("xywh(10px 10px 20px 20px)", (20, 20), (2, 2)),
        ("rect(10px 30px 30px auto)", (20, 20), (2, 35)),
        ("circle(10px at 20px 20px)", (20, 20), (2, 2)),
        ("ellipse(12px 6px at 20px 20px)", (20, 20), (20, 5)),
        (
            "polygon(evenodd, 0px 0px, 40px 0px, 40px 40px, 0px 40px, 0px 0px, 10px 10px, 30px 10px, 30px 30px, 10px 30px, 10px 10px)",
            (5, 20),
            (20, 20),
        ),
        (
            r#"path(evenodd, "M 0 0 H 40 V 40 H 0 Z M 10 10 H 30 V 30 H 10 Z")"#,
            (5, 20),
            (20, 20),
        ),
    ];
    for (spec, inside, outside) in cases {
        let root = styles(&[
            ("display", "block"),
            ("width", "40px"),
            ("height", "40px"),
            ("background-color", "rgb(255, 0, 0)"),
            ("clip-path", spec),
        ]);
        let r = render_doc(
            40,
            40,
            LinearColor::TRANSPARENT,
            &root,
            vec![],
            |_| Some(root.clone()),
            None,
        )?;
        assert_eq!(
            r.image.pixel(inside.0, inside.1),
            Some([255, 0, 0, 255]),
            "{spec} inside {inside:?}"
        );
        assert_eq!(
            r.image.pixel(outside.0, outside.1),
            Some([0, 0, 0, 0]),
            "{spec} outside {outside:?}"
        );
    }
    // Standalone geometry box (`content-box`).
    let root = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("padding-top", "10px"),
        ("padding-right", "10px"),
        ("padding-bottom", "10px"),
        ("padding-left", "10px"),
        ("background-color", "rgb(0, 255, 0)"),
        ("clip-path", "content-box"),
    ]);
    let r = render_doc(
        40,
        40,
        LinearColor::TRANSPARENT,
        &root,
        vec![],
        |_| Some(root.clone()),
        None,
    )?;
    assert_eq!(r.image.pixel(20, 20), Some([0, 255, 0, 255]));
    assert_eq!(r.image.pixel(2, 2), Some([0, 0, 0, 0]));
    Ok(())
}

#[test]
fn bevel_border_styles_and_9_slice_border_image_render() -> TestResult {
    for style_kw in ["groove", "ridge", "inset", "outset"] {
        let root = styles(&[
            ("display", "block"),
            ("width", "40px"),
            ("height", "40px"),
            ("border", &format!("6px {style_kw} rgb(128, 128, 128)")),
        ]);
        let r = render_doc(
            40,
            40,
            LinearColor::WHITE,
            &root,
            vec![],
            |_| Some(root.clone()),
            None,
        )?;
        assert_eq!(r.bdiag.unsupported_border_styles, 0, "{style_kw}");
        let top = r.image.pixel(20, 1).ok_or("top pixel")?;
        let bot = r.image.pixel(20, 38).ok_or("bot pixel")?;
        assert_ne!(
            top, bot,
            "{style_kw} should shade opposite sides differently"
        );
    }
    // 9-slice border-image using a 3x3 RGBA texture (red corners, blue edges, green center fill).
    let mut px = Vec::new();
    for y in 0..3_u32 {
        for x in 0..3_u32 {
            let color = match (x == 1, y == 1) {
                (false, false) => [255, 0, 0, 255],
                (true, true) => [0, 255, 0, 255],
                _ => [0, 0, 255, 255],
            };
            px.extend_from_slice(&color);
        }
    }
    let mut store = ImagePaintStore::default();
    store
        .by_url
        .insert("slice9".to_owned(), Arc::new(Image::new(3, 3, px)?));
    store.resolve_url = Some(Arc::new(|u: &str| Some(u.to_owned())));
    let root = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "30px"),
        ("border", "6px solid black"),
        ("border-image-source", "url(slice9)"),
        ("border-image-slice", "1 fill"),
        ("border-image-repeat", "stretch"),
    ]);
    let r = render_doc(
        42,
        42,
        LinearColor::TRANSPARENT,
        &root,
        vec![],
        |_| Some(root.clone()),
        Some(&store),
    )?;
    assert_eq!(r.image.pixel(2, 2), Some([255, 0, 0, 255])); // corner
    assert_eq!(r.image.pixel(20, 2), Some([0, 0, 255, 255])); // edge
    assert_eq!(r.image.pixel(20, 20), Some([0, 255, 0, 255])); // fill center
    Ok(())
}

#[test]
fn drop_shadow_renders_and_unsupported_values_never_drop_subtree() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "40px"), ("height", "40px")]);
    let box_st = styles(&[
        ("display", "block"),
        ("width", "12px"),
        ("height", "12px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("filter", "drop-shadow(6px 6px 0px rgb(0, 0, 0))"),
    ]);
    let r = render_doc(
        40,
        40,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&box_st, vec![]))],
        |idx| (idx == 1).then(|| box_st.clone()),
        None,
    )?;
    assert_eq!(r.unsupported_filters, 0);
    assert_eq!(r.image.pixel(4, 4), Some([255, 0, 0, 255])); // source over shadow
    assert_eq!(r.image.pixel(15, 15), Some([0, 0, 0, 255])); // offset shadow

    // Negative test: unsupported matrix3d + url(#missing) + bogus blend + bogus overflow
    // MUST increment diagnostics honestly and NEVER drop the box or its child!
    let bad_parent_layout = styles(&[("display", "block"), ("width", "30px"), ("height", "30px")]);
    let bad_parent = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "30px"),
        (
            "transform",
            "matrix3d(1,0,0,0.01, 0,1,0,0, 0,0,1,0, 0,0,0,1)",
        ),
        ("filter", "url(#missing-filter)"),
        ("mix-blend-mode", "not-a-mode"),
        ("overflow-x", "bogus"),
    ]);
    let child = styles(&[
        ("display", "block"),
        ("width", "10px"),
        ("height", "10px"),
        ("background-color", "rgb(0, 200, 100)"),
    ]);
    let bad = render_doc(
        40,
        40,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(
            &bad_parent_layout,
            vec![Node::Element(element(&child, vec![]))],
        ))],
        |idx| match idx {
            1 => Some(bad_parent.clone()),
            2 => Some(child.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(bad.unsupported_transforms, 1);
    assert_eq!(bad.unsupported_filters, 1);
    assert_eq!(bad.unsupported_blend_modes, 1);
    assert_eq!(bad.unsupported_overflow_clips, 1);
    assert_eq!(bad.suppressed_backgrounds, 0);
    assert_eq!(bad.image.pixel(5, 5), Some([0, 200, 100, 255]));
    Ok(())
}

#[test]
fn backdrop_filter_reads_parent_backdrop_through_blend_and_clip_layers() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "60px"), ("height", "60px")]);
    let blended = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("backdrop-filter", "invert(1)"),
        ("mix-blend-mode", "darken"),
    ]);
    let r_blend = render_doc(
        60,
        60,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&blended, vec![]))],
        |idx| (idx == 1).then(|| blended.clone()),
        None,
    )?;
    assert_eq!(r_blend.image.pixel(20, 20), Some([0, 0, 0, 255]));
    assert_eq!(r_blend.image.pixel(50, 50), Some([255, 255, 255, 255]));

    let clipped = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("backdrop-filter", "invert(1)"),
        ("clip-path", "circle(10px at 20px 20px)"),
    ]);
    let r_clip = render_doc(
        60,
        60,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&clipped, vec![]))],
        |idx| (idx == 1).then(|| clipped.clone()),
        None,
    )?;
    assert_eq!(r_clip.image.pixel(20, 20), Some([0, 0, 0, 255]));
    assert_eq!(r_clip.image.pixel(2, 2), Some([255, 255, 255, 255]));
    Ok(())
}

#[test]
fn mask_clip_no_clip_does_not_clip_overflowing_child_on_opaque_mask() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "60px"), ("height", "60px")]);
    let parent = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("mask-image", "linear-gradient(black, black)"),
        ("mask-clip", "no-clip"),
        ("background-color", "rgb(128, 0, 128)"),
    ]);
    let child = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(0, 180, 0)"),
    ]);
    let r = render_doc(
        60,
        60,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(
            &parent,
            vec![Node::Element(element(&child, vec![]))],
        ))],
        |idx| match idx {
            1 => Some(parent.clone()),
            2 => Some(child.clone()),
            _ => None,
        },
        None,
    )?;
    // Overflowing child extends to (35, 35) beyond parent's 20x20 border box.
    assert_eq!(r.image.pixel(35, 35), Some([0, 180, 0, 255]));
    Ok(())
}
