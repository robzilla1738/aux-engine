#![forbid(unsafe_code)]

//! End-to-end R16 tests for CSS Transforms Module Level 2:
//! `perspective`, `perspective-origin`, `transform-style: preserve-3d` vs `flat`,
//! `backface-visibility`, non-affine `matrix3d()`, `rotate3d()`, 3D
//! `transform-origin`, near-plane clipping, depth sorting, intersecting plane
//! BSP splitting, perspective-warped images, and projective hit testing.

use std::sync::Arc;

use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentTree, Node, layout};
use ae_paint::builder::{DisplayListBuilder, StyleMap, fragment_slot};
use ae_paint::{
    DisplayList, ImagePaintStore, Matrix4, PaintPropertyTrees, hit_test, lower_display_list,
};
use ae_raster::{CpuRasterizer, Image, LinearColor, Point};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    for (name, value) in pairs {
        properties.insert(
            *name,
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
    list: DisplayList,
    trees: PaintPropertyTrees,
    unsupported_transforms: usize,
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
    let pdiag = builder.property_diagnostics();
    let trees = builder.properties().clone();
    let scene = lower_display_list(w, h, bg, &list, &trees)?;
    let image = CpuRasterizer::new().rasterize(&scene)?;
    Ok(Rendered {
        image,
        list,
        trees,
        unsupported_transforms: pdiag.unsupported_transforms,
    })
}

#[test]
fn perspective_rotate_x_foreshortens_top_edge_narrower_than_bottom() -> TestResult {
    let root = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
        ("perspective", "120px"),
        ("perspective-origin", "50px 50px"),
    ]);
    let card = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "20px"),
        ("top", "20px"),
        ("width", "60px"),
        ("height", "60px"),
        ("background-color", "rgb(0, 128, 255)"),
        ("transform", "rotateX(55deg)"),
    ]);
    let r = render_doc(
        100,
        100,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&card, vec![]))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(card.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.unsupported_transforms, 0);
    assert_eq!(r.image.pixel(50, 50), Some([0, 128, 255, 255]));
    // Near the top corner (farther from viewer -> pinched inward), white.
    assert_eq!(r.image.pixel(22, 36), Some([255, 255, 255, 255]));
    // Near the bottom corner (closer to viewer -> flared outward), blue.
    assert_eq!(r.image.pixel(22, 64), Some([0, 128, 255, 255]));
    Ok(())
}

#[test]
fn backface_visibility_hidden_culls_reversed_plane_while_visible_keeps_it() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "60px"), ("height", "60px")]);
    let hidden = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "perspective(200px) rotateY(180deg)"),
        ("backface-visibility", "hidden"),
    ]);
    let visible = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "perspective(200px) rotateY(180deg)"),
        ("backface-visibility", "visible"),
    ]);
    let r_hidden = render_doc(
        60,
        60,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&hidden, vec![]))],
        |idx| (idx == 1).then(|| hidden.clone()),
        None,
    )?;
    assert_eq!(r_hidden.image.pixel(20, 20), Some([255, 255, 255, 255]));
    assert!(hit_test(Point { x: 20.0, y: 20.0 }, &r_hidden.list, &r_hidden.trees)?.is_none());

    let r_visible = render_doc(
        60,
        60,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&visible, vec![]))],
        |idx| (idx == 1).then(|| visible.clone()),
        None,
    )?;
    assert_eq!(r_visible.image.pixel(20, 20), Some([255, 0, 0, 255]));
    assert!(
        hit_test(
            Point { x: 20.0, y: 20.0 },
            &r_visible.list,
            &r_visible.trees
        )?
        .is_some()
    );
    Ok(())
}

#[test]
fn preserve_3d_depth_sorts_translate_z_planes_over_dom_order() -> TestResult {
    let root = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("perspective", "400px"),
        ("transform-style", "preserve-3d"),
    ]);
    let front = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "translateZ(40px)"),
    ]);
    let back = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(0, 180, 0)"),
        ("transform", "translateZ(-40px)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![
            Node::Element(element(&front, vec![])),
            Node::Element(element(&back, vec![])),
        ],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(front.clone()),
            2 => Some(back.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.image.pixel(35, 35), Some([255, 0, 0, 255]));
    Ok(())
}

#[test]
fn preserve_3d_bsp_splits_intersecting_planes_correctly() -> TestResult {
    let root = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
        ("perspective", "500px"),
        ("perspective-origin", "50px 50px"),
        ("transform-style", "preserve-3d"),
    ]);
    let plane_red = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "20px"),
        ("top", "20px"),
        ("width", "60px"),
        ("height", "60px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "rotateY(45deg)"),
    ]);
    let plane_blue = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "20px"),
        ("top", "20px"),
        ("width", "60px"),
        ("height", "60px"),
        ("background-color", "rgb(0, 0, 255)"),
        ("transform", "rotateY(-45deg)"),
    ]);
    let r = render_doc(
        100,
        100,
        LinearColor::WHITE,
        &root,
        vec![
            Node::Element(element(&plane_red, vec![])),
            Node::Element(element(&plane_blue, vec![])),
        ],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(plane_red.clone()),
            2 => Some(plane_blue.clone()),
            _ => None,
        },
        None,
    )?;
    let left_z = Matrix4::rotation_y(45_f32.to_radians()).transform_point4(-20.0, 0.0, 0.0)[2];
    let (closer_left, closer_right) = if left_z > 0.0 {
        ([255, 0, 0, 255], [0, 0, 255, 255])
    } else {
        ([0, 0, 255, 255], [255, 0, 0, 255])
    };
    assert_eq!(r.image.pixel(35, 50), Some(closer_left));
    assert_eq!(r.image.pixel(65, 50), Some(closer_right));
    Ok(())
}

#[test]
fn non_affine_matrix3d_rotate3d_origin_z_and_near_plane_clip_safely() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let m3d = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(20, 150, 80)"),
        (
            "transform",
            "matrix3d(1,0,0,0, 0,1,0,0, 0,0,1,-0.004, 10,10,0,1)",
        ),
        ("transform-origin", "50% 50% 10px"),
    ]);
    let r_m3d = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&m3d, vec![]))],
        |idx| (idx == 1).then(|| m3d.clone()),
        None,
    )?;
    assert_eq!(r_m3d.unsupported_transforms, 0);
    assert_eq!(r_m3d.image.pixel(30, 30), Some([20, 150, 80, 255]));
    assert!(hit_test(Point { x: 30.0, y: 30.0 }, &r_m3d.list, &r_m3d.trees)?.is_some());

    let r3d = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "30px"),
        ("background-color", "rgb(180, 50, 180)"),
        ("transform", "perspective(100px) rotate3d(1, 1, 0, 40deg)"),
    ]);
    let near = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "60px"),
        ("height", "60px"),
        ("background-color", "rgb(255, 128, 0)"),
        (
            "transform",
            "perspective(50px) translateZ(30px) rotateX(75deg)",
        ),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![
            Node::Element(element(&r3d, vec![])),
            Node::Element(element(&near, vec![])),
        ],
        |idx| match idx {
            1 => Some(r3d.clone()),
            2 => Some(near.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.unsupported_transforms, 0);
    assert!(
        r.image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| *p != [255, 255, 255, 255])
    );
    Ok(())
}

#[test]
fn flat_flattens_child_while_preserve_3d_composes_full_matrix() -> TestResult {
    let flat_root = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("transform", "rotateY(60deg)"),
        ("transform-style", "flat"),
    ]);
    let child = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(0, 0, 200)"),
        ("transform", "rotateY(-60deg)"),
    ]);
    let p3d_root = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("transform", "rotateY(60deg)"),
        ("transform-style", "preserve-3d"),
    ]);
    let r_flat = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &flat_root,
        vec![Node::Element(element(&child, vec![]))],
        |idx| match idx {
            0 => Some(flat_root.clone()),
            1 => Some(child.clone()),
            _ => None,
        },
        None,
    )?;
    let r_p3d = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &p3d_root,
        vec![Node::Element(element(&child, vec![]))],
        |idx| match idx {
            0 => Some(p3d_root.clone()),
            1 => Some(child.clone()),
            _ => None,
        },
        None,
    )?;
    let m_flat = r_flat
        .trees
        .transforms
        .to_root_3d(r_flat.list.items[0].transform)?;
    let m_p3d = r_p3d
        .trees
        .transforms
        .to_root_3d(r_p3d.list.items[0].transform)?;
    assert!(
        (m_p3d.m[0] - 1.0).abs() < 1.0e-3,
        "preserve-3d got {}",
        m_p3d.m[0]
    );
    assert!(
        (m_flat.m[0] - 0.25).abs() < 1.0e-3,
        "flat got {}",
        m_flat.m[0]
    );
    Ok(())
}

#[test]
fn projected_image_above_the_warp_budget_still_draws() -> TestResult {
    // A full-screen image at 2x device scale projects to more pixels than one
    // warp buffer may hold; it must be drawn in bounded strips, never dropped.
    let (w, h) = (2200_u32, 2000_u32);
    let mut red = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        red.extend_from_slice(&[255, 0, 0, 255]);
    }
    let image = Arc::new(Image::new(16, 16, red)?);
    let mut store = ae_paint::ImagePaintStore {
        resolve_url: Some(Arc::new(|url: &str| Some(url.to_owned()))),
        ..ae_paint::ImagePaintStore::default()
    };
    store.by_url.insert("big.png".to_owned(), image);
    let root = styles(&[("display", "block")]);
    let card = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "2200px"),
        ("height", "2000px"),
        ("background-image", "url(big.png)"),
        ("background-size", "100% 100%"),
        ("transform", "perspective(8000px) rotateX(2deg)"),
    ]);
    let r = render_doc(
        w,
        h,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&card, vec![]))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(card.clone()),
            _ => None,
        },
        Some(&store),
    )?;
    assert_eq!(r.unsupported_transforms, 0);
    // The projected quad covers the scene center; nothing may be dropped.
    assert_eq!(r.image.pixel(1100, 1000), Some([255, 0, 0, 255]));
    assert_eq!(r.image.pixel(300, 1700), Some([255, 0, 0, 255]));
    Ok(())
}

#[test]
fn grouping_opacity_forces_used_transform_style_flat() -> TestResult {
    // Spec: CSS Transforms 2 — grouping property values (opacity below 1)
    // force the used transform-style to flat, so children paint in order
    // instead of joining a 3D rendering context.
    let root = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("perspective", "400px"),
        ("transform-style", "preserve-3d"),
        ("opacity", "0.5"),
    ]);
    let front = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "translateZ(40px)"),
    ]);
    let back = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(0, 180, 0)"),
        ("transform", "translateZ(-40px)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![
            Node::Element(element(&front, vec![])),
            Node::Element(element(&back, vec![])),
        ],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(front.clone()),
            2 => Some(back.clone()),
            _ => None,
        },
        None,
    )?;
    // Flattened: the later DOM sibling paints on top despite its negative z.
    let Some([red, green, _, _]) = r.image.pixel(35, 35) else {
        return Err("missing pixel".into());
    };
    assert!(
        green > red,
        "opacity on the container must flatten the 3D context: got rgb({red}, {green}, ..)"
    );
    Ok(())
}

#[test]
fn plane_behind_the_viewer_is_neither_drawn_nor_hit() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let card = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "perspective(100px) translateZ(150px)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&card, vec![]))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(card.clone()),
            _ => None,
        },
        None,
    )?;
    // Entirely behind the eye: near-plane clipping draws nothing...
    assert_eq!(r.image.pixel(35, 35), Some([255, 255, 255, 255]));
    // ...and what is not drawn must not be clickable (the homography's
    // mirror image has negative homogeneous w).
    assert!(hit_test(Point { x: 35.0, y: 35.0 }, &r.list, &r.trees)?.is_none());
    Ok(())
}

#[test]
fn backdrop_filter_under_a_3d_transform_still_filters() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let base = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "80px"),
        ("height", "80px"),
        ("background-color", "rgb(255, 0, 0)"),
    ]);
    let glass = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "20px"),
        ("top", "20px"),
        ("width", "40px"),
        ("height", "40px"),
        ("backdrop-filter", "invert(1)"),
        ("transform", "perspective(600px) rotateY(20deg)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![
            Node::Element(element(&base, vec![])),
            Node::Element(element(&glass, vec![])),
        ],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(base.clone()),
            2 => Some(glass.clone()),
            _ => None,
        },
        None,
    )?;
    // The backdrop under the rotated glass inverts: red becomes cyan.
    let Some([red, green, blue, _]) = r.image.pixel(40, 40) else {
        return Err("missing pixel".into());
    };
    assert!(
        green > 128 && blue > 128 && red < 128,
        "backdrop under a 3D transform must filter: got rgb({red}, {green}, {blue})"
    );
    Ok(())
}

#[test]
fn alpha_masked_group_under_a_3d_transform_still_draws() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let masked = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "50px"),
        ("height", "50px"),
        ("background-color", "rgb(0, 0, 255)"),
        ("mask-image", "linear-gradient(rgb(0, 0, 0), rgb(0, 0, 0))"),
        ("transform", "perspective(600px) rotateY(25deg)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(&masked, vec![]))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(masked.clone()),
            _ => None,
        },
        None,
    )?;
    // A fully opaque mask keeps the box visible under the 3D transform.
    let Some([red, _, blue, _]) = r.image.pixel(35, 35) else {
        return Err("missing pixel".into());
    };
    assert!(
        blue > 200 && red < 64,
        "masked group under a 3D transform must draw: got rgb({red}, .., {blue})"
    );
    Ok(())
}

#[test]
fn animated_3d_transform_resolves_for_compositor_retargeting() -> TestResult {
    // Spec: CSS Transforms 2 §3 — an animated 3D transform must resolve to a
    // retargetable value instead of punting the whole animation tick.
    let style = styles(&[("transform", "perspective(500px) rotateY(40deg)")]);
    let border_box = ae_layout::PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let Some((local, opacity, _filter)) =
        ae_paint::resolve_animated_property_values(&style, border_box)
    else {
        return Err("animated 3D transform did not resolve".into());
    };
    assert!((opacity - 1.0).abs() < 1.0e-6);
    let ae_paint::AnimatedLocalTransform::ThreeD {
        matrix,
        perspective,
        preserve_3d,
        backface_hidden,
    } = local
    else {
        return Err("a rotateY transform must resolve as 3D".into());
    };
    assert!(!matrix.is_affine_2d());
    assert!(perspective.is_none());
    assert!(!preserve_3d);
    assert!(!backface_hidden);

    // Retargeting replaces the node's 3D matrix in place.
    let mut trees = PaintPropertyTrees::default();
    let root = ae_paint::TransformNodeId::ROOT;
    let id = trees.transforms.insert_3d(root, Matrix4::IDENTITY)?;
    trees.transforms.set_local_3d(id, matrix, perspective)?;
    assert_eq!(trees.transforms.local_3d(id)?, matrix);
    Ok(())
}

#[test]
fn a_context_inside_a_transformed_flat_parent_is_still_depth_sorted() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let wrapper = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("perspective", "500px"),
    ]);
    let scene = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("position", "relative"),
        ("transform-style", "preserve-3d"),
    ]);
    let face = |color: &str, depth: &str| {
        styles(&[
            ("display", "block"),
            ("position", "absolute"),
            ("left", "20px"),
            ("top", "20px"),
            ("width", "40px"),
            ("height", "40px"),
            ("background-color", color),
            ("transform", depth),
        ])
    };
    // The nearer plane comes first, so paint order alone would hide it.
    let near = face("rgb(255, 0, 0)", "translateZ(30px)");
    let far = face("rgb(0, 0, 255)", "translateZ(-30px)");
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(
            &wrapper,
            vec![Node::Element(element(
                &scene,
                vec![
                    Node::Element(element(&near, vec![])),
                    Node::Element(element(&far, vec![])),
                ],
            ))],
        ))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(wrapper.clone()),
            2 => Some(scene.clone()),
            3 => Some(near.clone()),
            4 => Some(far.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.image.pixel(40, 40), Some([255, 0, 0, 255]));
    Ok(())
}

#[test]
fn layout_containment_alone_does_not_flatten_preserve_3d() -> TestResult {
    for (value, expected) in [("layout", [255, 0, 0, 255]), ("paint", [0, 0, 255, 255])] {
        let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
        let scene = styles(&[
            ("display", "block"),
            ("width", "80px"),
            ("height", "80px"),
            ("position", "relative"),
            ("transform-style", "preserve-3d"),
            ("contain", value),
        ]);
        let face = |color: &str, depth: &str| {
            styles(&[
                ("display", "block"),
                ("position", "absolute"),
                ("left", "20px"),
                ("top", "20px"),
                ("width", "40px"),
                ("height", "40px"),
                ("background-color", color),
                ("transform", depth),
            ])
        };
        let near = face("rgb(255, 0, 0)", "translateZ(30px)");
        let far = face("rgb(0, 0, 255)", "translateZ(-30px)");
        let r = render_doc(
            80,
            80,
            LinearColor::WHITE,
            &root,
            vec![Node::Element(element(
                &scene,
                vec![
                    Node::Element(element(&near, vec![])),
                    Node::Element(element(&far, vec![])),
                ],
            ))],
            |idx| match idx {
                0 => Some(root.clone()),
                1 => Some(scene.clone()),
                2 => Some(near.clone()),
                3 => Some(far.clone()),
                _ => None,
            },
            None,
        )?;
        assert_eq!(r.image.pixel(40, 40), Some(expected), "contain: {value}");
    }
    Ok(())
}

#[test]
fn a_plane_behind_its_preserve_3d_parent_is_hidden_by_it() -> TestResult {
    let root = styles(&[("display", "block"), ("width", "80px"), ("height", "80px")]);
    let scene = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "80px"),
        ("position", "relative"),
        ("transform-style", "preserve-3d"),
        ("background-color", "rgb(0, 128, 0)"),
    ]);
    let behind = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "20px"),
        ("top", "20px"),
        ("width", "40px"),
        ("height", "40px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("transform", "translateZ(-30px)"),
    ]);
    let r = render_doc(
        80,
        80,
        LinearColor::WHITE,
        &root,
        vec![Node::Element(element(
            &scene,
            vec![Node::Element(element(&behind, vec![]))],
        ))],
        |idx| match idx {
            0 => Some(root.clone()),
            1 => Some(scene.clone()),
            2 => Some(behind.clone()),
            _ => None,
        },
        None,
    )?;
    assert_eq!(r.image.pixel(40, 40), Some([0, 128, 0, 255]));
    Ok(())
}
