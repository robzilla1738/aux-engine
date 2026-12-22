use std::sync::Arc;

use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentTree, Node, layout};
use ae_raster::{LinearColor, Point, Rect};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

use crate::PaintError;
use crate::builder::{DisplayListBuilder, StyleMap, fragment_slot};
use crate::lower::lower_display_list;
use crate::properties::{
    ClipNodeId, ClipShape, EffectNodeId, FilterEffect, ScrollNodeId, TransformNodeId,
};

use super::PropertyDiagnostics;

type TestResult = Result<(), String>;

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

fn fonts() -> Result<FontSet, String> {
    Ok(FontSet::new(vec![
        builtin_face().map_err(|err| err.to_string())?,
    ]))
}

fn element<'a>(style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
    ElementNode {
        node: None,
        first_line: None,
        marker: None,
        name: "",
        style,
        children,
    }
}

fn layout_document<'a>(
    root_style: &'a ComputedStyle,
    children: Vec<Node<'a>>,
) -> Result<FragmentTree, String> {
    let root = ElementNode {
        node: None,
        first_line: None,
        marker: None,
        name: "html",
        style: root_style,
        children,
    };
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    Ok(laid.fragment_tree)
}

fn preorder<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    out.push(fragment);
    for child in &fragment.children {
        preorder(child, out);
    }
}

fn fragments(tree: &FragmentTree) -> Vec<&Fragment> {
    let mut out = Vec::new();
    preorder(&tree.root, &mut out);
    out
}

fn style_map(
    fragments: &[&Fragment],
    style_at: impl Fn(usize, &Fragment) -> Option<ComputedStyle>,
) -> Result<StyleMap, String> {
    let mut map = StyleMap::new();
    for (index, fragment) in fragments.iter().enumerate() {
        if let Some(style) = style_at(index, fragment) {
            let index = u32::try_from(index).map_err(|err| err.to_string())?;
            map.insert(fragment_slot(index), Arc::new(style));
        }
    }
    Ok(map)
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn fragment_rect(fragment: &Fragment) -> Result<Rect, String> {
    Rect::from_xywh(
        fragment.rect.x as f32,
        fragment.rect.y as f32,
        fragment.rect.width as f32,
        fragment.rect.height as f32,
    )
    .map_err(|err| err.to_string())
}

fn paint<T>(result: Result<T, PaintError>) -> Result<T, String> {
    result.map_err(|err| err.to_string())
}

fn assert_close(actual: f32, expected: f32, label: &str) -> Result<(), String> {
    if (actual - expected).abs() > 1e-4 {
        return Err(format!("{label}: expected {expected}, got {actual}"));
    }
    Ok(())
}

#[test]
fn identity_styles_reference_the_root_property_nodes() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "none"),
            ("opacity", "1"),
            ("overflow-x", "visible"),
            ("overflow-y", "visible"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2, "root and child block");
    for item in &list.items {
        assert_eq!(item.transform, TransformNodeId::ROOT);
        assert_eq!(item.effect, EffectNodeId::ROOT);
        assert_eq!(item.scroll, ScrollNodeId::ROOT);
        assert!(item.clip.is_none());
    }
    let trees = builder.properties();
    assert!(
        trees.transforms.node(TransformNodeId(1)).is_err(),
        "identity transform must not create a node"
    );
    assert!(
        trees.effects.node(EffectNodeId(1)).is_err(),
        "opacity 1 must not create a group node"
    );
    assert!(
        trees.clips.node(ClipNodeId(0)).is_err(),
        "visible overflow must not create a clip"
    );
    assert_eq!(
        *builder.property_diagnostics(),
        PropertyDiagnostics::default()
    );
    Ok(())
}

#[test]
fn computed_identity_transform_is_elided() -> TestResult {
    let root_style = styles(&[
        ("height", "20px"),
        ("transform", "scale(1) translate(0px, 0px)"),
        ("transform-origin", "0px 0px"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(1) translate(0px, 0px)"),
            ("transform-origin", "0px 0px"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].transform, TransformNodeId::ROOT);
    assert_eq!(builder.property_diagnostics().transform_nodes, 0);
    Ok(())
}

#[test]
fn opacity_creates_groups_and_elides_opaque_siblings() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let half_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "0.5")]);
    let opaque_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(element(&half_style, Vec::new())),
            Node::Element(element(&opaque_style, Vec::new())),
        ],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 | 2 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        1 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("opacity", "0.5"),
        ])),
        _ => None,
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 3);
    assert_eq!(list.items[0].effect, EffectNodeId::ROOT);
    // Spec: CSS Color 3 §3.2 & CSS 2.2 Appendix E — the `opacity: 0.5` box
    // establishes a stacking context painted in step 8 after normal-flow
    // siblings, so the opaque sibling paints at index 1 and the grouped
    // sibling paints at index 2.
    assert_eq!(
        list.items[1].node,
        fragment_slot(2),
        "opaque sibling paints in normal flow"
    );
    assert_eq!(list.items[1].effect, EffectNodeId::ROOT, "opaque sibling");
    assert_eq!(
        list.items[2].node,
        fragment_slot(1),
        "opacity sibling paints as a stacking context"
    );
    let group = list.items[2].effect;
    assert_ne!(group, EffectNodeId::ROOT);
    let trees = builder.properties();
    assert_eq!(
        paint(trees.effects.node(group))?.parent,
        Some(EffectNodeId::ROOT)
    );
    assert_eq!(paint(trees.effects.opacity_to_root(group))?, 0.5);
    assert_eq!(builder.property_diagnostics().effect_nodes, 1);
    Ok(())
}

#[test]
fn nested_opacity_groups_compose_multiplicatively() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let half_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "0.5")]);
    let leaf_style = styles(&[("display", "block"), ("height", "5px"), ("opacity", "0.5")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(
            &half_style,
            vec![Node::Element(element(&leaf_style, Vec::new()))],
        ))],
    )?;
    let all = fragments(&tree);
    assert_eq!(all.len(), 3, "root, child, grandchild");
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        _ => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("opacity", "0.5"),
        ])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 3);
    let outer = list.items[1].effect;
    let inner = list.items[2].effect;
    assert_ne!(outer, EffectNodeId::ROOT);
    assert_ne!(inner, outer);
    let trees = builder.properties();
    assert_eq!(paint(trees.effects.node(inner))?.parent, Some(outer));
    assert_eq!(paint(trees.effects.opacity_to_root(inner))?, 0.25);
    assert_eq!(
        paint(trees.effects.chain_ids_to_root(inner))?.len(),
        3,
        "root, outer group, inner group"
    );
    assert_eq!(builder.property_diagnostics().effect_nodes, 2);
    Ok(())
}

#[test]
fn transform_list_composes_rightmost_first_about_the_origin() -> TestResult {
    let root_style = styles(&[
        ("height", "40px"),
        ("transform", "translate(10px, 0px) rotate(90deg)"),
        ("transform-origin", "0px 0px"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "translate(10px, 0px) rotate(90deg)"),
            ("transform-origin", "0px 0px"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    let node = list.items[0].transform;
    assert_ne!(node, TransformNodeId::ROOT);
    let world = paint(builder.properties().transforms.to_root(node))?;
    let rotated = world.transform_point(Point { x: 1.0, y: 0.0 });
    // rotate(90deg) first: (1, 0) -> (0, 1); translate(10px, 0) after: (10, 1).
    assert_close(rotated.x, 10.0, "x")?;
    assert_close(rotated.y, 1.0, "y")?;
    assert_close(world.a, 0.0, "a")?;
    assert_close(world.d, 0.0, "d")?;
    Ok(())
}

#[test]
fn transform_origin_is_the_default_border_box_center() -> TestResult {
    let root_style = styles(&[("height", "40px"), ("transform", "scale(2)")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(2)"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    let world = paint(
        builder
            .properties()
            .transforms
            .to_root(list.items[0].transform),
    )?;
    let rect = fragment_rect(&tree.root)?;
    let (center_x, center_y) = (
        rect.x0 + (rect.width() / 2.0),
        rect.y0 + (rect.height() / 2.0),
    );
    let center = world.transform_point(Point {
        x: center_x,
        y: center_y,
    });
    assert_close(center.x, center_x, "center x")?;
    assert_close(center.y, center_y, "center y")?;
    let corner = world.transform_point(Point {
        x: rect.x0,
        y: rect.y0,
    });
    assert_close(corner.x, center_x - (center_x - rect.x0) * 2.0, "corner x")?;
    assert_close(corner.y, center_y - (center_y - rect.y0) * 2.0, "corner y")?;
    Ok(())
}

#[test]
fn child_transform_nodes_nest_under_the_parent_node() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("transform", "translate(5px, 7px)")]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("width", "50px"),
        ("transform", "scale(2)"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "translate(5px, 7px)"),
        ])),
        1 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(2)"),
        ])),
        _ => None,
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2);
    let root_node = list.items[0].transform;
    let child_node = list.items[1].transform;
    assert_ne!(root_node, TransformNodeId::ROOT);
    assert_ne!(child_node, root_node);

    let trees = builder.properties();
    let root_local = paint(trees.transforms.node(root_node))?;
    let child_local = paint(trees.transforms.node(child_node))?;
    assert_eq!(child_local.parent, Some(root_node));
    assert_eq!(
        paint(trees.transforms.to_root(child_node))?,
        root_local.local.multiply(child_local.local)
    );

    // The child's center is a fixed point of its own scale and is translated by the parent.
    let rect = fragment_rect(all[1])?;
    let center = Point {
        x: rect.x0 + (rect.width() / 2.0),
        y: rect.y0 + (rect.height() / 2.0),
    };
    let moved = paint(trees.transforms.to_root(child_node))?.transform_point(center);
    assert_close(moved.x, center.x + 5.0, "child center x")?;
    assert_close(moved.y, center.y + 7.0, "child center y")?;
    Ok(())
}

#[test]
fn overflow_hidden_clips_descendants_to_the_padding_box() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("overflow-x", "hidden")]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("overflow-y", "hidden"),
    ]);
    let leaf_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(
            &child_style,
            vec![Node::Element(element(&leaf_style, Vec::new()))],
        ))],
    )?;
    let all = fragments(&tree);
    assert_eq!(all.len(), 3, "root, child, grandchild");
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("overflow-x", "hidden"),
        ])),
        1 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("overflow-y", "hidden"),
        ])),
        _ => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 3);
    assert!(
        list.items[0].clip.is_none(),
        "a box's own background is not clipped by its own overflow"
    );
    let outer = list.items[1].clip.ok_or("child must be clipped")?;
    let inner = list.items[2].clip.ok_or("grandchild must be clipped")?;
    assert_ne!(outer, inner);

    let trees = builder.properties();
    let outer_node = paint(trees.clips.node(outer))?;
    assert_eq!(outer_node.parent, None);
    assert_eq!(outer_node.transform, TransformNodeId::ROOT);
    assert_eq!(outer_node.shape, ClipShape::Rect(fragment_rect(all[1])?));
    let inner_node = paint(trees.clips.node(inner))?;
    assert_eq!(inner_node.parent, Some(outer));
    assert_eq!(
        paint(trees.clips.chain(inner))?.len(),
        2,
        "outer clip then inner clip"
    );
    assert_eq!(builder.property_diagnostics().clip_nodes, 2);
    Ok(())
}

#[test]
fn overflow_clip_with_a_border_clips_to_padding_box() -> TestResult {
    let root_style = styles(&[
        ("padding", "0px"),
        ("overflow-x", "hidden"),
        ("border-top-style", "solid"),
        ("border-top-width", "1px"),
    ]);
    let child_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("overflow-x", "hidden"),
            ("border-top-style", "solid"),
            ("border-top-width", "1px"),
        ])),
        _ => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    // Root background, root 1px top border, and clipped descendant all survive.
    assert_eq!(list.items.len(), 3);
    let diagnostics = builder.property_diagnostics();
    assert_eq!(diagnostics.unsupported_overflow_clips, 0);
    assert_eq!(diagnostics.clip_nodes, 1);
    assert_eq!(diagnostics.suppressed_backgrounds, 0);
    let clip_id = list.items[2].clip.ok_or("child must be clipped")?;
    let node = paint(builder.properties().clips.node(clip_id))?;
    let root_rect = fragment_rect(&tree.root)?;
    assert_eq!(
        node.shape,
        ClipShape::Rect(Rect {
            x0: root_rect.x0,
            y0: root_rect.y0 + 1.0,
            x1: root_rect.x1,
            y1: root_rect.y1,
        })
    );
    Ok(())
}

#[test]
fn uniform_border_radius_rounds_the_clip_and_lowers_to_clip_layer() -> TestResult {
    let radius = [
        ("border-top-left-radius", "4px"),
        ("border-top-right-radius", "4px"),
        ("border-bottom-right-radius", "4px"),
        ("border-bottom-left-radius", "4px"),
    ];
    let mut root_pairs = vec![("padding", "0px"), ("overflow-x", "hidden")];
    root_pairs.extend_from_slice(&radius);
    let root_style = styles(&root_pairs);
    let child_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        let mut pairs = vec![("background-color", "rgb(1, 2, 3)")];
        if index == 0 {
            pairs.push(("overflow-x", "hidden"));
            pairs.extend_from_slice(&radius);
        }
        Some(styles(&pairs))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(builder.property_diagnostics().rounded_backgrounds, 0);
    assert_eq!(builder.diagnostics().background_items, 2);
    let clip = list.items[1].clip.ok_or("child must be clipped")?;
    let node = paint(builder.properties().clips.node(clip))?;
    assert_eq!(
        node.shape,
        ClipShape::RoundedRect {
            rect: fragment_rect(&tree.root)?,
            radius: 4.0,
        }
    );
    let scene = paint(lower_display_list(
        200,
        100,
        LinearColor::BLACK,
        &list,
        builder.properties(),
    ))?;
    assert!(
        scene
            .commands
            .iter()
            .any(|c| matches!(c, ae_raster::DisplayCommand::EndClipLayer { .. })),
        "rounded clip lowers to an analytic clip layer"
    );
    Ok(())
}

#[test]
fn rounded_background_is_painted_with_a_rounded_path() -> TestResult {
    let root_style = styles(&[
        ("height", "20px"),
        ("border-top-left-radius", "5px"),
        ("border-top-right-radius", "5px"),
        ("border-bottom-right-radius", "5px"),
        ("border-bottom-left-radius", "5px"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("border-top-left-radius", "5px"),
            ("border-top-right-radius", "5px"),
            ("border-bottom-right-radius", "5px"),
            ("border-bottom-left-radius", "5px"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    // A6 paints the resolved radius as a rounded fill path instead of a
    // square rect; the effects layer must not also count it as unresolved.
    assert_eq!(list.items.len(), 1);
    assert!(matches!(
        list.items[0].kind,
        crate::DisplayItemKind::FillPath { .. }
    ));
    assert_eq!(builder.diagnostics().background_items, 1);
    Ok(())
}

#[test]
fn font_relative_and_calc_3d_transforms_resolve() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("transform", "translate3d(1em, 0, 0)")]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("transform", "translateY(calc(2px + 4px))"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        Some(if index == 0 {
            styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "translate3d(1em, 0, 0)"),
            ])
        } else {
            styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("transform", "translateY(calc(2px + 4px))"),
            ])
        })
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2);
    let diagnostics = builder.property_diagnostics();
    assert_eq!(diagnostics.unsupported_transforms, 0);
    assert_eq!(diagnostics.suppressed_backgrounds, 0);
    assert_eq!(diagnostics.transform_nodes, 2);
    let world = paint(
        builder
            .properties()
            .transforms
            .to_root(list.items[1].transform),
    )?;
    assert_close(world.e, 16.0, "1em x translation")?;
    assert_close(world.f, 6.0, "calc(2px + 4px) y translation")?;
    Ok(())
}

#[test]
fn blur_filter_shares_the_opacity_group_node() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("opacity", "0.5"),
        ("filter", "blur(2px)"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        _ => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("opacity", "0.5"),
            ("filter", "blur(2px)"),
        ])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2);
    let group = list.items[1].effect;
    let node = paint(builder.properties().effects.node(group))?;
    assert_eq!(node.opacity, 0.5);
    assert_eq!(node.filter, FilterEffect::Blur { radius: 2.0 });
    assert_eq!(builder.property_diagnostics().effect_nodes, 1);
    let scene = lower_display_list(200, 100, LinearColor::BLACK, &list, builder.properties())
        .map_err(|error| format!("blur must lower: {error:?}"))?;
    assert!(
        scene.commands.iter().any(|command| matches!(
            command,
            ae_raster::DisplayCommand::EndLayer {
                filter: ae_raster::LayerFilter::Blur { radius },
                ..
            } if (*radius - 2.0).abs() < f32::EPSILON
        )),
        "the blur becomes a layer filter"
    );
    Ok(())
}

#[test]
fn invert_filter_parses_one_function() -> TestResult {
    let full = styles(&[("filter", "invert(100%)")]);
    if super::filter_value(&full) != Some(FilterEffect::Invert { amount: 1.0 }) {
        return Err(format!(
            "invert(100%) parsed as {:?}",
            super::filter_value(&full)
        ));
    }
    let bare = styles(&[("filter", "invert()")]);
    if super::filter_value(&bare) != Some(FilterEffect::Invert { amount: 1.0 }) {
        return Err(format!(
            "invert() parsed as {:?}",
            super::filter_value(&bare)
        ));
    }
    let quarter = styles(&[("filter", "invert(0.25)")]);
    if super::filter_value(&quarter) != Some(FilterEffect::Invert { amount: 0.25 }) {
        return Err(format!(
            "invert(0.25) parsed as {:?}",
            super::filter_value(&quarter)
        ));
    }
    let listed = styles(&[("filter", "invert(100%) blur(1px)")]);
    if super::filter_value(&listed).is_some() {
        return Err("a filter list is not one effect slot".into());
    }
    Ok(())
}

#[test]
fn emitted_items_lower_through_the_builders_own_trees() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("width", "40px"),
        ("transform", "translate(3px, 4px)"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[("background-color", "rgb(1, 2, 3)")])),
        _ => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "translate(3px, 4px)"),
        ])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let scene = paint(lower_display_list(
        200,
        100,
        LinearColor::BLACK,
        &list,
        builder.properties(),
    ))?;

    assert_eq!(scene.commands.len(), 2);
    let child_rect = fragment_rect(all[1])?;
    let lowered = match &scene.commands[1] {
        ae_raster::DisplayCommand::SolidRect { rect, .. } => *rect,
        other => return Err(format!("expected a solid rect command, got {other:?}")),
    };
    assert_close(lowered.x0, child_rect.x0 + 3.0, "lowered x0")?;
    assert_close(lowered.y0, child_rect.y0 + 4.0, "lowered y0")?;
    Ok(())
}

#[test]
fn transform_origin_falls_back_to_the_center_for_a_single_value() -> TestResult {
    let root_style = styles(&[
        ("height", "40px"),
        ("transform", "scale(2)"),
        ("transform-origin", "10px"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(2)"),
            ("transform-origin", "10px"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let world = paint(
        builder
            .properties()
            .transforms
            .to_root(list.items[0].transform),
    )?;
    let rect = fragment_rect(&tree.root)?;
    // x = 10px, y = 50% of the border box.
    let origin = Point {
        x: rect.x0 + 10.0,
        y: rect.y0 + (rect.height() / 2.0),
    };
    let fixed = world.transform_point(origin);
    assert_close(fixed.x, origin.x, "origin x")?;
    assert_close(fixed.y, origin.y, "origin y")?;
    let corner = world.transform_point(Point {
        x: rect.x0,
        y: rect.y0,
    });
    assert_close(corner.x, origin.x + (rect.x0 - origin.x) * 2.0, "corner x")?;
    assert_close(corner.y, origin.y + (rect.y0 - origin.y) * 2.0, "corner y")?;
    Ok(())
}

#[test]
fn typed_percentage_origin_resolves_against_the_border_box() -> TestResult {
    let root_style = styles(&[
        ("width", "20px"),
        ("height", "20px"),
        ("transform", "scale(2)"),
        ("transform-origin", "25%"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(2)"),
            ("transform-origin", "25%"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let world = paint(
        builder
            .properties()
            .transforms
            .to_root(list.items[0].transform),
    )?;

    // x = 25% of 20px, y = the initial 50% of 20px.
    let origin = Point { x: 5.0, y: 10.0 };
    let fixed = world.transform_point(origin);
    assert_close(fixed.x, origin.x, "origin x")?;
    assert_close(fixed.y, origin.y, "origin y")?;
    let corner = world.transform_point(Point { x: 0.0, y: 0.0 });
    assert_close(corner.x, -5.0, "corner x")?;
    assert_close(corner.y, -10.0, "corner y")?;
    Ok(())
}

#[test]
fn percentage_border_radius_is_a_circle_on_a_square_box() -> TestResult {
    let radius = [
        ("border-top-left-radius", "50%"),
        ("border-top-right-radius", "50%"),
        ("border-bottom-right-radius", "50%"),
        ("border-bottom-left-radius", "50%"),
    ];
    let mut root_pairs = vec![
        ("width", "20px"),
        ("height", "20px"),
        ("padding", "0px"),
        ("overflow-x", "hidden"),
    ];
    root_pairs.extend_from_slice(&radius);
    let root_style = styles(&root_pairs);
    let child_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        let mut pairs = vec![("background-color", "rgb(1, 2, 3)")];
        if index == 0 {
            pairs.push(("overflow-x", "hidden"));
            pairs.extend_from_slice(&radius);
        }
        Some(styles(&pairs))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    // The root's own rounded background is item 0; the clipped child is item 1.
    let clip = list.items[1].clip.ok_or("child must be clipped")?;
    let node = paint(builder.properties().clips.node(clip))?;
    // A 50% radius on a 20x20 border box reduces to a 10px circle.
    assert_eq!(
        node.shape,
        ClipShape::RoundedRect {
            rect: fragment_rect(&tree.root)?,
            radius: 10.0,
        }
    );
    assert_eq!(builder.property_diagnostics().clip_nodes, 1);
    Ok(())
}

#[test]
fn unsupported_transform_origin_is_counted() -> TestResult {
    let root_style = styles(&[
        ("height", "40px"),
        ("transform", "scale(2)"),
        ("transform-origin", "left top bottom"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("transform", "scale(2)"),
            ("transform-origin", "left top bottom"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    assert_eq!(builder.property_diagnostics().suppressed_backgrounds, 0);
    assert_eq!(
        builder.property_diagnostics().unsupported_transform_origins,
        1
    );
    Ok(())
}

#[test]
fn percentage_opacity_is_grouped_and_clamped_opacity_is_elided() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("opacity", "25%")]);
    let child_style = styles(&[("display", "block"), ("height", "10px"), ("opacity", "1.5")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("opacity", "25%"),
        ])),
        _ => Some(styles(&[
            ("background-color", "rgb(1, 2, 3)"),
            ("opacity", "1.5"),
        ])),
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2);
    let group = list.items[0].effect;
    assert_eq!(
        paint(builder.properties().effects.opacity_to_root(group))?,
        0.25
    );
    assert_eq!(
        list.items[1].effect, group,
        "an opacity above 1 clamps to 1 and adds no group"
    );
    assert_eq!(builder.property_diagnostics().effect_nodes, 1);
    Ok(())
}

#[test]
fn backdrop_filter_renders_and_unsupported_blend_does_not_suppress() -> TestResult {
    let root_style = styles(&[
        ("height", "20px"),
        ("mix-blend-mode", "multiply"),
        ("backdrop-filter", "blur(2px) saturate(1.5)"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgba(255, 255, 255, 0.5)"),
            ("mix-blend-mode", "multiply"),
            ("backdrop-filter", "blur(2px) saturate(1.5)"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(
        list.items.len(),
        2,
        "backdrop-filter + background both emit"
    );
    assert!(matches!(
        list.items[0].kind,
        crate::DisplayItemKind::BackdropFilter { .. }
    ));
    let diagnostics = builder.property_diagnostics();
    assert_eq!(diagnostics.unsupported_blend_modes, 0);
    assert_eq!(diagnostics.unsupported_backdrop_filters, 0);
    assert_eq!(diagnostics.suppressed_backgrounds, 0);
    let scene = paint(lower_display_list(
        20,
        20,
        LinearColor::new(1.0, 0.0, 0.0, 1.0).map_err(|e| e.to_string())?,
        &list,
        builder.properties(),
    ))?;
    let image = ae_raster::CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    let px = image.pixel(5, 5).ok_or("missing pixel")?;
    assert!(px[0] > 180, "translucent glass over red keeps red glow");
    Ok(())
}

#[test]
fn grayscale_filter_parses_clamps_and_renders() -> TestResult {
    let zero = styles(&[("filter", "grayscale(0%)")]);
    assert_eq!(
        super::filter_value(&zero),
        Some(FilterEffect::Grayscale { amount: 0.0 })
    );
    let bare = styles(&[("filter", "grayscale()")]);
    assert_eq!(
        super::filter_value(&bare),
        Some(FilterEffect::Grayscale { amount: 1.0 })
    );
    let over = styles(&[("filter", "grayscale(250%)")]);
    assert_eq!(
        super::filter_value(&over),
        Some(FilterEffect::Grayscale { amount: 1.0 })
    );
    let neg = styles(&[("filter", "grayscale(-10%)")]);
    assert_eq!(super::filter_value(&neg), None);

    let root_style = styles(&[("height", "20px"), ("filter", "grayscale(100%)")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(255, 0, 0)"),
            ("filter", "grayscale(100%)"),
        ]))
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    assert_eq!(list.items.len(), 1);
    assert_eq!(builder.property_diagnostics().unsupported_filters, 0);
    let scene = paint(lower_display_list(
        20,
        20,
        LinearColor::BLACK,
        &list,
        builder.properties(),
    ))?;
    let image = ae_raster::CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    let px = image.pixel(5, 5).ok_or("missing pixel")?;
    assert_eq!(px[0], px[1]);
    assert_eq!(px[1], px[2]);
    assert!(
        px[0] > 50 && px[0] < 60,
        "Rec.709 red luminance ~54, got {px:?}"
    );
    Ok(())
}

#[test]
fn sepia_and_filter_lists_render() -> TestResult {
    let root_style = styles(&[("height", "20px"), ("filter", "sepia(50%) brightness(1.2)")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[
            ("background-color", "rgb(100, 120, 140)"),
            ("filter", "sepia(50%) brightness(1.2)"),
        ]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    assert_eq!(builder.property_diagnostics().unsupported_filters, 0);
    assert_eq!(builder.property_diagnostics().effect_nodes, 2);
    let scene = paint(lower_display_list(
        20,
        20,
        LinearColor::BLACK,
        &list,
        builder.properties(),
    ))?;
    let image = ae_raster::CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    let px = image.pixel(5, 5).ok_or("missing pixel")?;
    assert!(px[0] > px[2], "sepia warms blue-gray toward red/yellow");
    Ok(())
}

#[test]
fn filter_list_executes_left_to_right_for_direct_and_layered_groups() -> TestResult {
    // Spec: CSS Filter Effects 1 §6 — filter functions apply in list order.
    // On black `#000`:
    // - `invert(100%) brightness(50%)` -> white -> 50% gray (~128).
    // - `brightness(50%) invert(100%)` -> black -> white (255).
    let render_single = |filter: &str| -> Result<[u8; 4], String> {
        let root_style = styles(&[("height", "20px"), ("filter", filter)]);
        let tree = layout_document(&root_style, Vec::new())?;
        let all = fragments(&tree);
        let map = style_map(&all, |_, _| {
            Some(styles(&[
                ("background-color", "rgb(0, 0, 0)"),
                ("filter", filter),
            ]))
        })?;
        let mut builder = DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        let scene = paint(lower_display_list(
            20,
            20,
            LinearColor::WHITE,
            &list,
            builder.properties(),
        ))?;
        let image = ae_raster::CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| err.to_string())?;
        image.pixel(5, 5).ok_or_else(|| "missing pixel".to_owned())
    };

    let inv_then_dim = render_single("invert(100%) brightness(50%)")?;
    assert!(
        (115..=140).contains(&inv_then_dim[0]),
        "invert then brightness(50%) on black should yield ~50% gray, got {inv_then_dim:?}"
    );
    let dim_then_inv = render_single("brightness(50%) invert(100%)")?;
    assert_eq!(
        dim_then_inv,
        [255, 255, 255, 255],
        "brightness(50%) then invert on black should yield white"
    );

    // Chained colorization filter on `#000` (invert -> sepia -> saturate -> hue-rotate)
    // must produce a vivid chromatic blue/cyan tint, never greyscale.
    let chain =
        "invert(53%) sepia(62%) saturate(3361%) hue-rotate(164deg) brightness(100%) contrast(101%)";
    let direct_px = render_single(chain)?;
    let direct_chroma = direct_px[..3].iter().copied().max().unwrap_or(0)
        - direct_px[..3].iter().copied().min().unwrap_or(0);
    assert!(
        direct_chroma > 100 && direct_px[2] > direct_px[0],
        "direct chained colorization must be vivid blue/cyan, got {direct_px:?}"
    );

    // Multi-item isolated layer group must execute in the exact same order.
    let root_style = styles(&[("height", "20px"), ("width", "20px"), ("filter", chain)]);
    let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |idx, _| {
        if idx == 0 {
            Some(styles(&[
                ("background-color", "rgb(0, 0, 0)"),
                ("filter", chain),
            ]))
        } else {
            Some(styles(&[("background-color", "rgb(0, 0, 0)")]))
        }
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    assert_eq!(list.items.len(), 2);
    let scene = paint(lower_display_list(
        20,
        20,
        LinearColor::WHITE,
        &list,
        builder.properties(),
    ))?;
    let image = ae_raster::CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    let layer_px = image.pixel(5, 5).ok_or("missing layer pixel")?;
    let layer_chroma = layer_px[..3].iter().copied().max().unwrap_or(0)
        - layer_px[..3].iter().copied().min().unwrap_or(0);
    assert!(
        layer_chroma > 100 && layer_px[2] > layer_px[0],
        "isolated layer chained colorization must be vivid blue/cyan, got {layer_px:?}"
    );
    Ok(())
}

#[test]
fn clip_path_inset_clips_own_background_and_descendants() -> TestResult {
    let root_style = styles(&[("height", "40px"), ("width", "40px")]);
    let child_style = styles(&[("display", "block"), ("height", "40px"), ("width", "40px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |idx, _| {
        if idx == 0 {
            Some(styles(&[
                ("background-color", "rgb(255, 0, 0)"),
                ("clip-path", "inset(20px 0 0 round 6px)"),
            ]))
        } else {
            Some(styles(&[("background-color", "rgb(0, 0, 255)")]))
        }
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let scene = paint(lower_display_list(
        40,
        40,
        LinearColor::WHITE,
        &list,
        builder.properties(),
    ))?;
    let image = ae_raster::CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())?;
    // Top half (y < 20) is clipped away by `inset(20px 0 0 ...)` -> white canvas shows.
    assert_eq!(
        image.pixel(20, 10).ok_or("missing top pixel")?,
        [255, 255, 255, 255]
    );
    // Bottom half (y = 30) paints the child blue inside the clip.
    assert_eq!(
        image.pixel(20, 30).ok_or("missing bottom pixel")?,
        [0, 0, 255, 255]
    );
    Ok(())
}

#[test]
fn webkit_backdrop_filter_and_scale_calc_resolve_cleanly() -> TestResult {
    let root_style = styles(&[("height", "40px"), ("width", "40px")]);
    let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |idx, _| {
        if idx == 1 {
            Some(styles(&[
                ("background-color", "rgb(0, 255, 0)"),
                ("-webkit-backdrop-filter", "blur(4px)"),
                ("transform", "scale(calc(13 / 16))"),
            ]))
        } else {
            None
        }
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    assert!(
        list.items
            .iter()
            .any(|item| matches!(item.kind, crate::DisplayItemKind::BackdropFilter { .. }))
    );
    let diag = builder.property_diagnostics();
    assert_eq!(diag.unsupported_transforms, 0);
    assert_eq!(diag.unsupported_backdrop_filters, 0);
    assert_eq!(diag.suppressed_backgrounds, 0);
    Ok(())
}

#[test]
fn unitless_zero_angles_and_individual_transforms_resolve_cleanly() -> TestResult {
    // Spec: CSS Transforms 1 §15 (`<angle> | <zero>` in Tailwind v3 transforms)
    // and CSS Transforms 2 §2.1 (`translate`, `rotate`, `scale` + `transform`).
    let root_style = styles(&[("height", "40px"), ("width", "40px")]);
    let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let tw_v3 =
        "translate(0, 3px) rotate(0) skewX(0) skewY(0) scaleX(1) scaleY(1) rotateX(0) rotateY(0)";
    let map = style_map(&all, |idx, _| {
        if idx == 0 {
            Some(styles(&[
                ("translate", "10px 4px"),
                ("rotate", "90deg"),
                ("scale", "2"),
                ("transform-origin", "0 0"),
            ]))
        } else {
            Some(styles(&[
                ("background-color", "rgb(255, 0, 0)"),
                ("transform", tw_v3),
            ]))
        }
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let diag = builder.property_diagnostics();
    assert_eq!(diag.unsupported_transforms, 0);
    assert_eq!(diag.suppressed_backgrounds, 0);
    assert_eq!(list.items.len(), 1);
    // Verify root individual transform matrix: translate(10, 4) * rotate(90deg) * scale(2)
    // maps (1, 0) -> (10, 6).
    let child_item = list.items.last().ok_or("missing child display item")?;
    let world = paint(
        builder
            .properties()
            .transforms
            .to_root(child_item.transform),
    )?;
    let origin_mapped = world.transform_point(Point::new(0.0, 0.0).map_err(|err| err.to_string())?);
    // Root translates (0, 0) -> (10, 4); child translates (0, 3) -> scaled/rotated by root
    // (0, 3) -> scale(2) = (0, 6) -> rotate(90deg) = (-6, 0) -> translate(10, 4) = (4, 4).
    assert!((origin_mapped.x - 4.0).abs() < 1e-3);
    assert!((origin_mapped.y - 4.0).abs() < 1e-3);
    Ok(())
}

#[test]
fn rotated_linear_gradient_rect_lowers_to_fill_gradient() -> TestResult {
    // Spec: CSS Transforms 1 §5 & CSS Images 3 §3.2 — a rotated two-stop
    // linear-gradient rectangle lowers cleanly as a transformed FillGradient
    // quad instead of failing with PaintError::Unsupported.
    let root_style = styles(&[("height", "40px"), ("width", "40px")]);
    let child_style = styles(&[("display", "block"), ("height", "20px"), ("width", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |idx, _| {
        if idx == 1 {
            Some(styles(&[
                (
                    "background-image",
                    "linear-gradient(to right, rgb(255, 0, 0), rgb(0, 0, 255))",
                ),
                ("transform", "rotate(45deg)"),
            ]))
        } else {
            None
        }
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let scene = paint(lower_display_list(
        40,
        40,
        LinearColor::BLACK,
        &list,
        builder.properties(),
    ))?;
    assert!(
        scene
            .commands
            .iter()
            .any(|cmd| matches!(cmd, ae_raster::DisplayCommand::FillGradient { .. }))
    );
    Ok(())
}
