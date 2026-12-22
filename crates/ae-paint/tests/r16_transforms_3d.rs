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
