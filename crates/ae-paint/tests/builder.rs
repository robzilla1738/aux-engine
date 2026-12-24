//! Display-list builder over real `ae-layout` fragment trees.
//!
//! These are engine tests, not WPT or Chromium reftest runs. They pin the
//! pre-order fragment identity contract, background geometry against real
//! fragment rects, paint order, and the diagnostics that distinguish skipped
//! paint inputs from transparent ones.

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::color::Rgba;
use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentKind, FragmentTree, Node, layout};
use ae_paint::{
    BuildDiagnostics, DisplayItem, DisplayItemKind, DisplayListBuilder, StyleMap,
    build_display_list, fragment_slot,
};
use ae_raster::{Color, LinearColor, Rect};
use ae_style::computed::{ComputedStyle, PropertyValue, compute_value};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), String>;

fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    for (name, value) in pairs {
        properties.insert(
            name,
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
        name: "",
        style,
        node: None,
        first_line: None,
        marker: None,
        children,
    }
}

fn layout_document<'a>(
    root_style: &'a ComputedStyle,
    children: Vec<Node<'a>>,
) -> Result<FragmentTree, String> {
    let root = ElementNode {
        name: "html",
        style: root_style,
        node: None,
        first_line: None,
        marker: None,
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
fn expected_rect(fragment: &Fragment) -> Result<Rect, String> {
    Rect::from_xywh(
        fragment.rect.x as f32,
        fragment.rect.y as f32,
        fragment.rect.width as f32,
        fragment.rect.height as f32,
    )
    .map_err(|err| err.to_string())
}

fn linear(color: Rgba) -> Result<LinearColor, String> {
    Color::srgb(color.r, color.g, color.b, color.a)
        .map(Color::to_linear_srgb)
        .map_err(|err| err.to_string())
}

fn solid(item: &DisplayItem) -> Result<(&Rect, &LinearColor), String> {
    match &item.kind {
        DisplayItemKind::SolidRect { rect, color } => Ok((rect, color)),
        other => Err(format!("expected a solid rect, got {other:?}")),
    }
}

fn kinds(tree: &FragmentTree) -> Vec<FragmentKind> {
    fragments(tree)
        .iter()
        .map(|fragment| fragment.kind.clone())
        .collect()
}

#[test]
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn root_background_paints_the_layout_border_box() -> TestResult {
    let root_style = styles(&[("padding", "1px"), ("background-color", "rgb(16, 32, 48)")]);
    let child_style = styles(&[("display", "block"), ("height", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| styles(&[("background-color", "rgb(16, 32, 48)")]))
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].node, fragment_slot(0));
    let (rect, color) = solid(&list.items[0])?;
    assert_eq!(*rect, expected_rect(&tree.root)?);
    assert_eq!(*color, linear(Rgba::from_u8(16, 32, 48, 255))?);
    // The root border box is the padded 200px-wide document.
    assert_eq!(rect.x0, 0.0);
    assert_eq!(rect.y0, 0.0);
    assert_eq!(rect.x1, 200.0);
    assert_eq!(rect.y1, tree.root.rect.height as f32);
    Ok(())
}

#[test]
fn preorder_paints_parent_before_children() -> TestResult {
    let root_style = styles(&[("background-color", "rgb(255, 0, 0)"), ("padding", "0px")]);
    let a_style = styles(&[("display", "block"), ("height", "20px")]);
    let b_style = styles(&[("display", "block"), ("height", "30px")]);
    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, fragment| match index {
        0 => Some(styles(&[("background-color", "rgb(255, 0, 0)")])),
        1 => Some(styles(&[("background-color", "rgb(0, 255, 0)")])),
        _ if fragment.kind == FragmentKind::Block => {
            Some(styles(&[("background-color", "rgb(0, 0, 255)")]))
        }
        _ => None,
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 3);
    assert_eq!(
        list.items.iter().map(|item| item.node).collect::<Vec<_>>(),
        vec![fragment_slot(0), fragment_slot(1), fragment_slot(2)]
    );
    let first = solid(&list.items[0])?;
    let second = solid(&list.items[1])?;
    let third = solid(&list.items[2])?;
    assert_eq!(*first.0, expected_rect(&tree.root)?);
    assert_eq!(*second.0, expected_rect(all[1])?);
    assert_eq!(*third.0, expected_rect(all[2])?);
    // The second child is placed directly below the first by normal flow.
    assert_eq!(third.0.y0, second.0.y1);
    assert_eq!(*first.1, linear(Rgba::from_u8(255, 0, 0, 255))?);
    assert_eq!(*second.1, linear(Rgba::from_u8(0, 255, 0, 255))?);
    assert_eq!(*third.1, linear(Rgba::from_u8(0, 0, 255, 255))?);
    Ok(())
}

#[test]
fn transparent_and_missing_styles_emit_nothing() -> TestResult {
    let root_style = styles(&[("background-color", "transparent"), ("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| styles(&[("background-color", "transparent")]))
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 0);
    assert_eq!(all.len(), 2, "root plus one child block");
    let mut builder = DisplayListBuilder::new(&tree, &map);
    assert_eq!(builder.build().items.len(), 0);
    assert_eq!(builder.diagnostics().styled_fragments, 1);
    assert_eq!(builder.diagnostics().unstyled_fragments, 1);
    assert_eq!(builder.diagnostics().background_items, 0);
    Ok(())
}

#[test]
fn semi_transparent_background_keeps_straight_alpha() -> TestResult {
    let root_style = styles(&[
        ("height", "10px"),
        ("background-color", "rgba(255, 0, 0, 0.5)"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| styles(&[("background-color", "rgba(255, 0, 0, 0.5)")]))
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    let (_, color) = solid(&list.items[0])?;
    assert_eq!(
        *color,
        LinearColor {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 0.5,
        }
    );
    Ok(())
}

#[test]
fn currentcolor_background_resolves_against_computed_color() -> TestResult {
    let root_style = styles(&[
        ("height", "10px"),
        ("color", "rgb(0, 128, 0)"),
        ("background-color", "currentcolor"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| {
            styles(&[
                ("color", "rgb(0, 128, 0)"),
                ("background-color", "currentcolor"),
            ])
        })
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    let (_, color) = solid(&list.items[0])?;
    assert_eq!(*color, linear(Rgba::from_u8(0, 128, 0, 255))?);
    Ok(())
}

#[test]
fn unresolved_background_value_is_counted_not_approximated() -> TestResult {
    let root_style = styles(&[("background-color", "linear-gradient(red, blue)")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| styles(&[("background-color", "linear-gradient(red, blue)")]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(
        *builder.diagnostics(),
        BuildDiagnostics {
            fragments: all.len(),
            styled_fragments: 1,
            unstyled_fragments: all.len() - 1,
            background_items: 0,
            unresolved_backgrounds: 1,
            invalid_rects: 0,
            empty_backgrounds: 0,
            border_items: 0,
            outline_items: 0,
            unresolved_borders: 0,
            unsupported_border_styles: 0,
            unresolved_border_radii: 0,
            unsupported_radius_borders: 0,
            collapsed_table_borders: 0,
            unresolved_outlines: 0,
            image_items: 0,
            svg_surface_pixels: 0,
            svg_output: 0,
            unsupported_svg_surfaces: 0,
            unresolved_images: 0,
            column_rule_items: 0,
            unresolved_column_rules: 0,
        }
    );
    assert!(matches!(
        root_style.get("background-color"),
        Some(PropertyValue::Tokens(_))
    ));
    Ok(())
}

#[test]
fn non_border_box_background_clip_is_reported_not_overpainted() -> TestResult {
    let root_style = styles(&[
        ("height", "10px"),
        ("background-color", "rgb(1, 2, 3)"),
        ("background-clip", "border-area"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 0).then(|| {
            styles(&[
                ("background-color", "rgb(1, 2, 3)"),
                ("background-clip", "border-area"),
            ])
        })
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().unresolved_backgrounds, 1);
    assert_eq!(builder.diagnostics().background_items, 0);
    Ok(())
}

#[test]
fn zero_area_background_is_counted_not_emitted() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let zero_style = styles(&[("display", "block"), ("height", "0px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&zero_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| {
        (index == 1).then(|| styles(&[("background-color", "rgb(10, 20, 30)")]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().empty_backgrounds, 1);
    assert_eq!(builder.diagnostics().background_items, 0);
    assert_eq!(builder.diagnostics().styled_fragments, 1);
    assert_eq!(builder.diagnostics().unstyled_fragments, 1);
    Ok(())
}

#[test]
fn line_box_paints_nothing_and_an_inline_run_paints_its_background() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let text_style = styles(&[("color", "black")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&text_style, vec![Node::Text("hi")]))],
    )?;
    let all = fragments(&tree);
    let present = kinds(&tree);
    assert!(present.contains(&FragmentKind::Line));
    assert!(present.contains(&FragmentKind::Text));

    // Give every fragment — including line and text — a background. The root
    // block paints its border box. A text run with no `display` is an inline,
    // so it paints that background on the run. A line box still paints nothing.
    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(1, 2, 3)")]))
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    let text_index = all
        .iter()
        .position(|fragment| fragment.kind == FragmentKind::Text)
        .ok_or("missing text fragment")?;
    let rects: Vec<&DisplayItem> = list
        .items
        .iter()
        .filter(|item| matches!(&item.kind, DisplayItemKind::SolidRect { .. }))
        .collect();
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0].node, fragment_slot(0));
    assert_eq!(*solid(rects[0])?.0, expected_rect(&tree.root)?);
    let text_slot = u32::try_from(text_index).map_err(|err| err.to_string())?;
    assert_eq!(rects[1].node, fragment_slot(text_slot));
    assert_eq!(*solid(rects[1])?.0, expected_rect(all[text_index])?);
    assert_eq!(builder.diagnostics().styled_fragments, all.len());
    assert_eq!(builder.diagnostics().background_items, 1);
    assert_eq!(
        builder.diagnostics().unstyled_fragments,
        0,
        "every fragment had a style entry"
    );
    assert_eq!(builder.text_diagnostics().glyph_runs, 1);
    Ok(())
}

#[test]
fn table_row_and_cell_backgrounds_follow_preorder_and_fragment_rects() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let table_style = styles(&[("display", "table")]);
    let row_style = styles(&[("display", "table-row")]);
    let cell_style = styles(&[("display", "table-cell")]);
    let text_style = styles(&[("color", "black")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(
            &table_style,
            vec![Node::Element(element(
                &row_style,
                vec![Node::Element(element(
                    &cell_style,
                    vec![Node::Element(element(&text_style, vec![Node::Text("x")]))],
                ))],
            ))],
        ))],
    )?;
    let all = fragments(&tree);
    let present = kinds(&tree);
    assert!(present.contains(&FragmentKind::Table));
    assert!(present.contains(&FragmentKind::TableRow));
    assert!(present.contains(&FragmentKind::TableCell));

    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(4, 5, 6)")]))
    })?;
    let list = build_display_list(&tree, &map);

    // Root block, table wrapper, row, and cell paint rects. The inner text run
    // is an inline, so it paints one more rect on its own fragment. The line
    // box still paints nothing.
    let painted: Vec<(usize, &Fragment)> = all
        .iter()
        .enumerate()
        .filter(|(_, fragment)| {
            matches!(
                fragment.kind,
                FragmentKind::Block
                    | FragmentKind::Table
                    | FragmentKind::TableRow
                    | FragmentKind::TableCell
            )
        })
        .map(|(index, fragment)| (index, *fragment))
        .collect();
    let rects: Vec<&DisplayItem> = list
        .items
        .iter()
        .filter(|item| matches!(&item.kind, DisplayItemKind::SolidRect { .. }))
        .collect();
    let text_index = all
        .iter()
        .position(|fragment| fragment.kind == FragmentKind::Text)
        .ok_or("missing text fragment")?;
    assert_eq!(rects.len(), painted.len() + 1);
    for (item, (index, fragment)) in rects.iter().copied().zip(&painted) {
        let index = u32::try_from(*index).map_err(|err| err.to_string())?;
        assert_eq!(item.node, fragment_slot(index));
        assert_eq!(*solid(item)?.0, expected_rect(fragment)?);
    }
    let text_item = rects[painted.len()];
    let text_slot = u32::try_from(text_index).map_err(|err| err.to_string())?;
    assert_eq!(text_item.node, fragment_slot(text_slot));
    assert_eq!(*solid(text_item)?.0, expected_rect(all[text_index])?);
    Ok(())
}

#[test]
fn float_and_inline_block_paint_in_tree_preorder() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let float_style = styles(&[("float", "left"), ("width", "50px"), ("height", "20px")]);
    let inline_block_style = styles(&[
        ("display", "inline-block"),
        ("width", "30px"),
        ("height", "10px"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&inline_block_style, Vec::new())),
        ],
    )?;
    let all = fragments(&tree);
    let present = kinds(&tree);
    assert!(
        present
            .iter()
            .any(|kind| matches!(kind, FragmentKind::Float { .. }))
    );
    assert!(present.contains(&FragmentKind::InlineBlock));

    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(9, 9, 9)")]))
    })?;
    let list = build_display_list(&tree, &map);

    // Spec: CSS 2.2 Appendix E — block backgrounds (step 4), floats
    // (step 5), then inline-level boxes (step 6).
    let mut expected: Vec<(usize, &Fragment)> = all
        .iter()
        .enumerate()
        .filter(|(_, fragment)| {
            matches!(
                fragment.kind,
                FragmentKind::Block | FragmentKind::InlineBlock | FragmentKind::Float { .. }
            )
        })
        .map(|(index, fragment)| (index, *fragment))
        .collect();
    expected.sort_by_key(|(_, fragment)| match fragment.kind {
        FragmentKind::Block => 0u8,
        FragmentKind::Float { .. } => 1,
        FragmentKind::InlineBlock => 2,
        _ => 3,
    });
    assert_eq!(list.items.len(), expected.len());
    for (item, (index, fragment)) in list.items.iter().zip(&expected) {
        let index = u32::try_from(*index).map_err(|err| err.to_string())?;
        assert_eq!(item.node, fragment_slot(index));
        assert_eq!(*solid(item)?.0, expected_rect(fragment)?);
    }
    Ok(())
}

#[test]
fn flex_and_grid_containers_paint_their_fragment_boxes() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let flex_style = styles(&[("display", "flex"), ("height", "40px")]);
    let item_style = styles(&[("width", "20px"), ("height", "10px")]);
    let flex_tree = layout_document(
        &root_style,
        vec![Node::Element(element(
            &flex_style,
            vec![
                Node::Element(element(&item_style, Vec::new())),
                Node::Element(element(&item_style, Vec::new())),
            ],
        ))],
    )?;
    assert!(kinds(&flex_tree).contains(&FragmentKind::Flex));
    let all = fragments(&flex_tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(3, 4, 5)")]))
    })?;
    let list = build_display_list(&flex_tree, &map);
    // Root block, flex container, and its two items.
    assert_eq!(list.items.len(), 4);
    for (item, fragment) in list.items.iter().zip(&all) {
        assert_eq!(*solid(item)?.0, expected_rect(fragment)?);
    }

    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "20px 30px"),
        ("height", "40px"),
    ]);
    let grid_tree = layout_document(
        &root_style,
        vec![Node::Element(element(
            &grid_style,
            vec![
                Node::Element(element(&item_style, Vec::new())),
                Node::Element(element(&item_style, Vec::new())),
            ],
        ))],
    )?;
    assert!(kinds(&grid_tree).contains(&FragmentKind::Grid));
    let all = fragments(&grid_tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(3, 4, 5)")]))
    })?;
    let list = build_display_list(&grid_tree, &map);
    assert_eq!(list.items.len(), 4);
    for (item, fragment) in list.items.iter().zip(&all) {
        assert_eq!(*solid(item)?.0, expected_rect(fragment)?);
    }
    Ok(())
}

#[test]
fn visibility_hidden_box_paints_no_background_but_visible_child_does() -> TestResult {
    let root_style = styles(&[
        ("visibility", "hidden"),
        ("background-color", "rgb(255, 0, 0)"),
    ]);
    let child_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("visibility", "visible"),
        ("background-color", "rgb(0, 255, 0)"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| match index {
        0 => Some(styles(&[
            ("visibility", "hidden"),
            ("background-color", "rgb(255, 0, 0)"),
        ])),
        _ => Some(styles(&[
            ("visibility", "visible"),
            ("background-color", "rgb(0, 255, 0)"),
        ])),
    })?;

    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].node, fragment_slot(1));
    assert_eq!(
        *solid(&list.items[0])?.1,
        linear(Rgba::from_u8(0, 255, 0, 255))?
    );
    Ok(())
}

#[test]
fn rebuild_resets_diagnostics_and_repeats_the_same_list() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("background-color", "rgb(1, 2, 3)")]);
    let child_style = styles(&[("display", "block"), ("height", "12px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| {
        Some(styles(&[("background-color", "rgb(1, 2, 3)")]))
    })?;

    let mut builder = DisplayListBuilder::new(&tree, &map);
    let first = builder.build();
    let first_diagnostics = *builder.diagnostics();
    let second = builder.build();

    assert_eq!(first, second);
    assert_eq!(*builder.diagnostics(), first_diagnostics);
    assert_eq!(first_diagnostics.fragments, all.len());
    assert_eq!(first_diagnostics.background_items, 2);
    Ok(())
}

#[test]
fn node_slot_identity_is_generation_zero_preorder_index() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("height", "8px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;

    assert_eq!(fragment_slot(0), NodeSlot::new(0, 0));
    assert_eq!(fragment_slot(7), NodeSlot::new(7, 0));
    assert_ne!(fragment_slot(7), NodeSlot::new(7, 1));

    // Key only the second fragment: the first painted item must carry index 1.
    let mut map = StyleMap::new();
    map.insert(
        fragment_slot(1),
        Arc::new(styles(&[("background-color", "rgb(7, 0, 0)")])),
    );
    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].node, NodeSlot::new(1, 0));
    Ok(())
}

#[test]
fn solid_column_rule_paints_in_the_gap() -> TestResult {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "180px"),
        ("padding", "0px"),
        ("column-count", "2"),
        ("column-gap", "20px"),
        ("column-rule-style", "solid"),
        ("column-rule-width", "10px"),
    ]);
    let child = styles(&[("display", "block"), ("height", "30px")]);
    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&child, Vec::new())),
        ],
    )?;
    let all = fragments(&tree);
    let rule_index = all
        .iter()
        .position(|fragment| matches!(fragment.kind, FragmentKind::ColumnRule))
        .ok_or("missing column rule")?;
    let map = style_map(&all, |index, _| {
        (index == rule_index).then(|| styles(&[("column-rule-color", "red"), ("color", "black")]))
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    let (rect, color) = solid(&list.items[0])?;
    assert_eq!(*color, linear(Rgba::from_u8(255, 0, 0, 255))?);
    let rule = all[rule_index];
    let expected = expected_rect(rule)?;
    assert_eq!(*rect, expected);
    assert!((rule.rect.x - 85.0).abs() <= 0.01, "x {}", rule.rect.x);
    assert!((rule.rect.width - 10.0).abs() <= 0.01);
    assert_eq!(builder.diagnostics().column_rule_items, 1);
    assert_eq!(builder.diagnostics().unresolved_column_rules, 0);
    Ok(())
}

#[test]
fn static_flex_item_with_z_index_paints_above_later_auto_absolute() -> TestResult {
    let flex_style = styles(&[("display", "flex"), ("width", "200px"), ("height", "100px")]);
    let static_z_style = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "40px"),
        ("z-index", "3"),
    ]);
    let abs_auto_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "80px"),
        ("height", "40px"),
    ]);
    let tree = layout_document(
        &flex_style,
        vec![
            Node::Element(element(&static_z_style, Vec::new())),
            Node::Element(element(&abs_auto_style, Vec::new())),
        ],
    )?;
    let all = fragments(&tree);
    let red_slot = fragment_slot(1);
    let blue_slot = fragment_slot(2);
    let map = style_map(&all, |index, _| match index {
        1 => Some(styles(&[("background-color", "red"), ("z-index", "3")])),
        2 => Some(styles(&[
            ("position", "absolute"),
            ("background-color", "blue"),
        ])),
        _ => None,
    })?;
    let list = build_display_list(&tree, &map);
    assert_eq!(list.items.len(), 2);
    // Step 8 (`position: absolute; z-index: auto`) paints before Step 9 (`z-index: 3`).
    assert_eq!(list.items[0].node, blue_slot);
    assert_eq!(list.items[1].node, red_slot);
    Ok(())
}

fn named_element<'a>(
    node: NodeSlot,
    style: &'a ComputedStyle,
    children: Vec<Node<'a>>,
) -> ElementNode<'a> {
    ElementNode {
        name: "div",
        style,
        node: Some(node),
        first_line: None,
        marker: None,
        children,
    }
}

fn hit_at(scene: &ae_paint::HitTestScene, x: f32, y: f32) -> Result<Option<NodeSlot>, String> {
    Ok(scene
        .hit_test_point(ae_raster::Point { x, y })
        .map_err(|e| e.to_string())?
        .map(|r| r.dom_node))
}

#[test]
fn hit_test_scene_respects_transforms_clips_stacking_and_pointer_events() -> TestResult {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("height", "200px"),
    ]);
    let shifted_style = styles(&[
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "10px"),
        ("width", "40px"),
        ("height", "40px"),
        ("transform", "translate(80px, 20px)"),
        ("background-color", "red"),
    ]);
    let overlay_none_style = styles(&[
        ("position", "absolute"),
        ("left", "80px"),
        ("top", "20px"),
        ("width", "60px"),
        ("height", "60px"),
        ("z-index", "10"),
        ("pointer-events", "none"),
        ("background-color", "rgba(0,0,255,0.2)"),
    ]);
    let clip_parent_style = styles(&[
        ("position", "absolute"),
        ("left", "10px"),
        ("top", "100px"),
        ("width", "50px"),
        ("height", "50px"),
        ("overflow-x", "hidden"),
        ("overflow-y", "hidden"),
        ("border-top-left-radius", "25px"),
        ("border-top-right-radius", "25px"),
        ("border-bottom-right-radius", "25px"),
        ("border-bottom-left-radius", "25px"),
    ]);
    let clipped_child_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
        ("background-color", "green"),
    ]);

    let shifted_id = NodeSlot::new(10, 1);
    let overlay_id = NodeSlot::new(11, 1);
    let clip_parent_id = NodeSlot::new(12, 1);
    let clipped_child_id = NodeSlot::new(13, 1);

    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(named_element(shifted_id, &shifted_style, Vec::new())),
            Node::Element(named_element(overlay_id, &overlay_none_style, Vec::new())),
            Node::Element(named_element(
                clip_parent_id,
                &clip_parent_style,
                vec![Node::Element(named_element(
                    clipped_child_id,
                    &clipped_child_style,
                    Vec::new(),
                ))],
            )),
        ],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, fragment| match fragment.node {
        Some(n) if n == shifted_id => Some(shifted_style.clone()),
        Some(n) if n == overlay_id => Some(overlay_none_style.clone()),
        Some(n) if n == clip_parent_id => Some(clip_parent_style.clone()),
        Some(n) if n == clipped_child_id => Some(clipped_child_style.clone()),
        _ => None,
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let _ = builder.build();
    let scene = builder.hit_test_scene();

    // Unshifted original position (20, 20) misses shifted element.
    assert_eq!(hit_at(&scene, 20.0, 20.0)?, None);
    // Transformed position (100, 40) passes through `pointer-events: none` overlay to shifted element.
    assert_eq!(hit_at(&scene, 100.0, 40.0)?, Some(shifted_id));
    let bounds = scene
        .bounds_of(shifted_id)
        .map_err(|e| e.to_string())?
        .ok_or("shifted bounds missing")?;
    assert!((bounds.x0 - 90.0).abs() <= 0.1 && (bounds.y0 - 30.0).abs() <= 0.1);
    assert!((bounds.x1 - 130.0).abs() <= 0.1 && (bounds.y1 - 70.0).abs() <= 0.1);

    // Inside circular `border-radius: 25px` clip at center (35, 125) hits child.
    assert_eq!(hit_at(&scene, 35.0, 125.0)?, Some(clipped_child_id));
    // Corner outside circular `border-radius: 25px` clip (12, 102) is clipped out!
    assert_ne!(hit_at(&scene, 12.0, 102.0)?, Some(clipped_child_id));
    // Overflow outside clip box (80, 125) is clipped out.
    assert_eq!(hit_at(&scene, 80.0, 125.0)?, None);
    Ok(())
}

#[test]
fn hit_test_scene_nested_overflow_scroll_moves_paint_and_hit_identically() -> TestResult {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("height", "200px"),
    ]);
    let scroller_style = styles(&[
        ("display", "block"),
        ("width", "120px"),
        ("height", "60px"),
        ("overflow-y", "auto"),
    ]);
    let top_item_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "50px"),
        ("background-color", "red"),
    ]);
    let bottom_item_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "50px"),
        ("background-color", "blue"),
    ]);

    let scroller_id = NodeSlot::new(20, 1);
    let top_id = NodeSlot::new(21, 1);
    let bottom_id = NodeSlot::new(22, 1);

    let tree = layout_document(
        &root_style,
        vec![Node::Element(named_element(
            scroller_id,
            &scroller_style,
            vec![
                Node::Element(named_element(top_id, &top_item_style, Vec::new())),
                Node::Element(named_element(bottom_id, &bottom_item_style, Vec::new())),
            ],
        ))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, fragment| match fragment.node {
        Some(n) if n == scroller_id => Some(scroller_style.clone()),
        Some(n) if n == top_id => Some(top_item_style.clone()),
        Some(n) if n == bottom_id => Some(bottom_item_style.clone()),
        _ => None,
    })?;

    // Scroll = 0: (50, 20) hits top item; (50, 80) is outside scroller clip.
    let mut builder0 = DisplayListBuilder::new(&tree, &map);
    let _ = builder0.build();
    let scene0 = builder0.hit_test_scene();
    assert_eq!(hit_at(&scene0, 50.0, 20.0)?, Some(top_id));
    assert_eq!(hit_at(&scene0, 50.0, 80.0)?, None);
    let container = scene0
        .scroll_container_at(ae_raster::Point { x: 50.0, y: 20.0 })
        .map_err(|e| e.to_string())?
        .ok_or("missing scroll container")?;
    assert_eq!(container.dom_node, scroller_id);
    assert!((container.max_scroll_y - 40.0).abs() <= 0.5);

    // Scroll nested container down by 40px: bottom item moves from y=[50,100] to y=[10,60]!
    let mut builder1 = DisplayListBuilder::new(&tree, &map);
    let mut offsets = HashMap::new();
    offsets.insert(scroller_id, ae_raster::Point { x: 0.0, y: 40.0 });
    builder1.set_element_scroll_offsets(offsets);
    let list1 = builder1.build();
    let scene1 = builder1.hit_test_scene();

    assert_eq!(hit_at(&scene1, 50.0, 30.0)?, Some(bottom_id));
    // Scrolled top item is now clipped above y=0, and bottom item below y=60 is clipped too.
    assert_eq!(hit_at(&scene1, 50.0, 70.0)?, None);
    // Verify painted display item for bottom_id uses the exact same scrolled transform.
    let bottom_item = list1
        .items
        .iter()
        .find(|item| {
            matches!(
                item.kind,
                DisplayItemKind::SolidRect { color, .. }
                    if (color.b - 1.0).abs() < 0.01 && color.r < 0.01
            )
        })
        .ok_or("missing painted blue bottom item")?;
    let tx = builder1
        .properties()
        .transforms
        .to_root(bottom_item.transform)
        .map_err(|e| e.to_string())?;
    let painted_top = tx.transform_point(ae_raster::Point { x: 50.0, y: 50.0 });
    assert!(
        (painted_top.y - 10.0).abs() <= 0.1,
        "painted y should be shifted by -40px to 10.0, got {}",
        painted_top.y
    );
    Ok(())
}

#[test]
fn hit_test_scene_scroll_container_respects_stacking_order() -> TestResult {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("height", "200px"),
    ]);
    let modal_scroller_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "100px"),
        ("height", "50px"),
        ("z-index", "20"),
        ("overflow-y", "auto"),
    ]);
    let bg_scroller_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "100px"),
        ("height", "50px"),
        ("z-index", "1"),
        ("overflow-y", "auto"),
    ]);
    let tall_child_style = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "120px"),
        ("background-color", "gray"),
    ]);

    let modal_id = NodeSlot::new(30, 1);
    let modal_child_id = NodeSlot::new(31, 1);
    let bg_id = NodeSlot::new(32, 1);
    let bg_child_id = NodeSlot::new(33, 1);

    let tree = layout_document(
        &root_style,
        vec![
            Node::Element(named_element(
                modal_id,
                &modal_scroller_style,
                vec![Node::Element(named_element(
                    modal_child_id,
                    &tall_child_style,
                    Vec::new(),
                ))],
            )),
            Node::Element(named_element(
                bg_id,
                &bg_scroller_style,
                vec![Node::Element(named_element(
                    bg_child_id,
                    &tall_child_style,
                    Vec::new(),
                ))],
            )),
        ],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, fragment| match fragment.node {
        Some(n) if n == modal_id => Some(modal_scroller_style.clone()),
        Some(n) if n == bg_id => Some(bg_scroller_style.clone()),
        Some(n) if n == modal_child_id || n == bg_child_id => Some(tall_child_style.clone()),
        _ => None,
    })?;
    let mut builder = DisplayListBuilder::new(&tree, &map);
    let _ = builder.build();
    let scene = builder.hit_test_scene();

    // Even though `bg_id` appears later in DOM order, `modal_id` has z-index: 20.
    let target = scene
        .scroll_container_at(ae_raster::Point { x: 40.0, y: 25.0 })
        .map_err(|e| e.to_string())?
        .ok_or("missing modal scroll container")?;
    assert_eq!(target.dom_node, modal_id);
    Ok(())
}
