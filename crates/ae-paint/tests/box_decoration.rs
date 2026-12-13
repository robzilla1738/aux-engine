//! Box-decoration geometry over real `ae-layout` fragment trees.
//!
//! These are engine tests, not WPT or Chromium reftest runs. They pin border,
//! radius, outline, and collapsing-table geometry against the fragment rects the
//! layout engine produced, and they pin the diagnostics that keep unsupported
//! decoration visible instead of approximated.

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::color::Rgba;
use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentKind, FragmentTree, Node, layout};
use ae_paint::{
    BuildDiagnostics, DisplayItem, DisplayItemKind, PaintPropertyTrees, StyleMap,
    build_display_list, fragment_slot, hit_test,
};
use ae_raster::{Color, CpuRasterizer, LinearColor, Point, Rect};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), String>;

const TOP_COLOR: &str = "rgb(255, 0, 0)";
const RIGHT_COLOR: &str = "rgb(0, 255, 0)";
const BOTTOM_COLOR: &str = "rgb(0, 0, 255)";
const LEFT_COLOR: &str = "rgb(255, 255, 0)";

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Result<Rect, String> {
    Rect::new(x0, y0, x1, y1).map_err(|err| err.to_string())
}

fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut properties = HashMap::new();
    for (name, value) in pairs {
        properties.insert(
            (*name).to_owned(),
            compute_value(name, &parse_component_values_str(value)),
        );
    }
    ComputedStyle {
        properties,
        custom_properties: HashMap::new(),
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

fn fill_color(item: &DisplayItem) -> Option<LinearColor> {
    match &item.kind {
        DisplayItemKind::FillPath { color, .. } | DisplayItemKind::SolidRect { color, .. } => {
            Some(*color)
        }
        DisplayItemKind::LinearGradientRect { .. }
        | DisplayItemKind::GlyphRun(_)
        | DisplayItemKind::RepeatedImage { .. }
        | DisplayItemKind::Image(_) => None,
    }
}

fn fill_bounds(item: &DisplayItem) -> Option<Rect> {
    match &item.kind {
        DisplayItemKind::FillPath { path, .. } => path.control_bounds(),
        DisplayItemKind::SolidRect { rect, .. }
        | DisplayItemKind::RepeatedImage { rect, .. }
        | DisplayItemKind::LinearGradientRect { rect, .. } => Some(*rect),
        DisplayItemKind::Image(tile) => Some(tile.rect),
        DisplayItemKind::GlyphRun(_) => None,
    }
}

fn single_child(tree: &FragmentTree) -> Result<&Fragment, String> {
    let all = fragments(tree);
    // Fragment one is the first in-flow child of the root block.
    let Some(child) = all.get(1) else {
        let kinds: Vec<FragmentKind> = all.iter().map(|item| item.kind.clone()).collect();
        return Err(format!("layout produced no child fragment: {kinds:?}"));
    };
    Ok(*child)
}

fn rasterize(list: &ae_paint::DisplayList) -> Result<ae_raster::scene::Image, String> {
    let trees = PaintPropertyTrees::new();
    let scene = ae_paint::lower_display_list(64, 64, LinearColor::TRANSPARENT, list, &trees)
        .map_err(|err| err.to_string())?;
    CpuRasterizer::new()
        .rasterize(&scene)
        .map_err(|err| err.to_string())
}

#[test]
fn per_side_borders_tile_the_fragment_border_box() -> TestResult {
    let root_style = styles(&[
        ("padding", "0px"),
        ("height", "20px"),
        ("border-top-width", "2px"),
        ("border-right-width", "4px"),
        ("border-bottom-width", "6px"),
        ("border-left-width", "8px"),
        ("border-top-style", "solid"),
        ("border-right-style", "solid"),
        ("border-bottom-style", "solid"),
        ("border-left-style", "solid"),
    ]);
    let tree = layout_document(&root_style, Vec::new())?;
    let border_box = expected_rect(&tree.root)?;

    let painted = styles(&[
        ("border-top-width", "2px"),
        ("border-right-width", "4px"),
        ("border-bottom-width", "6px"),
        ("border-left-width", "8px"),
        ("border-top-style", "solid"),
        ("border-right-style", "solid"),
        ("border-bottom-style", "solid"),
        ("border-left-style", "solid"),
        ("border-top-color", TOP_COLOR),
        ("border-right-color", RIGHT_COLOR),
        ("border-bottom-color", BOTTOM_COLOR),
        ("border-left-color", LEFT_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let list = build_display_list(&tree, &map);

    // Lay-out geometry is the only source of truth: the fragment border box
    // already includes the asymmetric border widths.
    assert_eq!(
        border_box.width(),
        200.0,
        "the root border box fills the 200px viewport"
    );
    assert_eq!(
        border_box.height(),
        20.0 + 2.0 + 6.0,
        "content plus vertical borders"
    );
    assert_eq!(list.items.len(), 4, "one mitered trapezoid per side");
    let bands = [
        rect(
            border_box.x0,
            border_box.y0,
            border_box.x1,
            border_box.y0 + 2.0,
        )?,
        rect(
            border_box.x1 - 4.0,
            border_box.y0,
            border_box.x1,
            border_box.y1,
        )?,
        rect(
            border_box.x0,
            border_box.y1 - 6.0,
            border_box.x1,
            border_box.y1,
        )?,
        rect(
            border_box.x0,
            border_box.y0,
            border_box.x0 + 8.0,
            border_box.y1,
        )?,
    ];
    let colors = [
        linear(Rgba::from_u8(255, 0, 0, 255))?,
        linear(Rgba::from_u8(0, 255, 0, 255))?,
        linear(Rgba::from_u8(0, 0, 255, 255))?,
        linear(Rgba::from_u8(255, 255, 0, 255))?,
    ];
    for (item, (band, color)) in list.items.iter().zip(bands.iter().zip(colors)) {
        assert_eq!(fill_bounds(item), Some(*band));
        assert_eq!(fill_color(item), Some(color));
    }

    // The four trapezoids tile the ring: a point on each side hits the list and
    // the padding box is empty.
    let trees = PaintPropertyTrees::new();
    let inside_left = Point {
        x: border_box.x0 + 2.0,
        y: f32::midpoint(border_box.y0, border_box.y1),
    };
    assert!(hit_test(inside_left, &list, &trees).is_ok_and(|hit| hit.is_some()));
    let padding_box = Point {
        x: border_box.x0 + (border_box.x1 - border_box.x0) / 2.0,
        y: f32::midpoint(border_box.y0, border_box.y1),
    };
    assert!(hit_test(padding_box, &list, &trees).is_ok_and(|hit| hit.is_none()));
    Ok(())
}

#[test]
fn uniform_solid_border_is_one_ring_with_an_empty_padding_box() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "20px"), ("height", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("border-width", "4px"),
        ("border-style", "solid"),
        ("border-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1, "a uniform border is one ring path");
    assert_eq!(fill_bounds(&list.items[0]), Some(border_box));
    assert_eq!(builder.diagnostics().border_items, 1);

    // The band paints and the padding box stays empty.
    let image = rasterize(&list)?;
    assert_eq!(image.pixel(2, 10), Some([255, 0, 0, 255]));
    assert_eq!(image.pixel(10, 10), Some([0, 0, 0, 0]));
    Ok(())
}

#[test]
fn border_radius_clips_the_background_to_the_corner_arcs() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "20px"), ("height", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("background-color", "rgb(0, 128, 0)"),
        ("border-radius", "10px"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    assert_eq!(fill_bounds(&list.items[0]), Some(border_box));
    let image = rasterize(&list)?;
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]), "corner is clipped");
    assert_eq!(image.pixel(10, 10), Some([0, 128, 0, 255]));
    Ok(())
}

#[test]
fn rounded_border_follows_the_corner_arcs_and_leaves_a_hole() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "40px"), ("height", "40px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("border-width", "4px"),
        ("border-style", "solid"),
        ("border-color", TOP_COLOR),
        ("border-radius", "8px"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let list = build_display_list(&tree, &map);

    assert_eq!(list.items.len(), 1);
    assert_eq!(fill_bounds(&list.items[0]), Some(border_box));
    let image = rasterize(&list)?;
    assert_eq!(image.pixel(2, 20), Some([255, 0, 0, 255]), "left band");
    assert_eq!(image.pixel(20, 20), Some([0, 0, 0, 0]), "padding box");
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]), "rounded corner");
    Ok(())
}

#[test]
fn outline_offset_paints_a_band_outside_the_border_box() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "10px"), ("height", "10px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("outline-width", "2px"),
        ("outline-style", "solid"),
        ("outline-color", TOP_COLOR),
        ("outline-offset", "3px"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 1);
    assert_eq!(builder.diagnostics().outline_items, 1);
    let bounds = fill_bounds(&list.items[0]).ok_or("outline needs path bounds")?;
    assert_eq!(bounds.x0, border_box.x0 - 5.0);
    assert_eq!(bounds.y0, border_box.y0 - 5.0);
    assert_eq!(bounds.x1, border_box.x1 + 5.0);
    assert_eq!(bounds.y1, border_box.y1 + 5.0);

    // The band runs from offset to offset + width: outside the border box and
    // inside the expanded outline box.
    let trees = PaintPropertyTrees::new();
    let hit = |x: f32, y: f32| hit_test(Point { x, y }, &list, &trees);
    assert!(hit(border_box.x0 - 4.0, border_box.y0 - 4.0).is_ok_and(|hit| hit.is_some()));
    assert!(hit(border_box.x0 - 2.0, border_box.y0 - 2.0).is_ok_and(|hit| hit.is_none()));
    assert!(hit(border_box.x0 + 5.0, border_box.y0 + 5.0).is_ok_and(|hit| hit.is_none()));
    Ok(())
}

#[test]
fn background_paints_below_the_border_of_the_same_box() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "20px"), ("height", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("background-color", "rgb(0, 0, 128)"),
        ("border-width", "2px"),
        ("border-style", "solid"),
        ("border-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let list = build_display_list(&tree, &map);

    // CSS 2.2 Appendix E: the background of a box paints below its border.
    assert_eq!(list.items.len(), 2);
    assert!(matches!(
        list.items[0].kind,
        DisplayItemKind::SolidRect { rect, .. } if rect == border_box
    ));
    assert!(matches!(
        list.items[1].kind,
        DisplayItemKind::FillPath { .. }
    ));
    Ok(())
}

#[test]
fn border_style_none_ignores_the_declared_widths() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let painted = styles(&[
        ("border-top-width", "4px"),
        ("border-right-width", "4px"),
        ("border-bottom-width", "4px"),
        ("border-left-width", "4px"),
        ("border-top-style", "none"),
        ("border-right-style", "hidden"),
        ("border-bottom-style", "none"),
        ("border-left-style", "hidden"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(
        *builder.diagnostics(),
        BuildDiagnostics {
            fragments: all.len(),
            styled_fragments: 1,
            unstyled_fragments: all.len() - 1,
            ..BuildDiagnostics::default()
        }
    );
    Ok(())
}

#[test]
fn transparent_border_color_paints_nothing() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let painted = styles(&[
        ("border-width", "4px"),
        ("border-style", "solid"),
        ("border-color", "rgba(0, 0, 0, 0)"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().border_items, 0);
    assert_eq!(builder.diagnostics().unresolved_borders, 0);
    assert_eq!(builder.diagnostics().unsupported_border_styles, 0);
    Ok(())
}

#[test]
fn unsupported_border_style_is_counted_not_painted() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    // `groove` is a valid computed style that layout refuses, so only the paint
    // side table carries it.
    let painted = styles(&[
        ("border-top-width", "4px"),
        ("border-top-style", "groove"),
        ("border-top-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().unsupported_border_styles, 1);
    assert_eq!(builder.diagnostics().border_items, 0);
    Ok(())
}

#[test]
fn font_relative_border_width_is_counted_not_approximated() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let painted = styles(&[
        ("border-top-width", "1em"),
        ("border-top-style", "solid"),
        ("border-top-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().unresolved_borders, 1);
    assert_eq!(builder.diagnostics().border_items, 0);
    Ok(())
}

#[test]
fn differing_sides_with_a_radius_are_counted_not_mis_painted() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "20px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let painted = styles(&[
        ("border-width", "4px"),
        ("border-style", "solid"),
        ("border-top-color", TOP_COLOR),
        ("border-right-color", RIGHT_COLOR),
        ("border-radius", "6px"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 0).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().unsupported_radius_borders, 1);
    assert_eq!(builder.diagnostics().border_items, 0);
    Ok(())
}

#[test]
fn double_border_paints_two_bands_around_the_padding_box() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "30px"), ("height", "30px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("border-width", "6px"),
        ("border-style", "double"),
        ("border-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 2, "double is two bands");
    assert_eq!(builder.diagnostics().border_items, 2);

    // 6px double: bands at 0..2 and 4..6 along the left edge.
    let trees = PaintPropertyTrees::new();
    let hit = |x: f32, y: f32| hit_test(Point { x, y }, &list, &trees);
    let mid_y = border_box.y1 / 2.0;
    assert!(hit(border_box.x0 + 1.0, mid_y).is_ok_and(|hit| hit.is_some()));
    assert!(hit(border_box.x0 + 3.0, mid_y).is_ok_and(|hit| hit.is_none()));
    assert!(hit(border_box.x0 + 5.0, mid_y).is_ok_and(|hit| hit.is_some()));
    Ok(())
}

#[test]
fn dashed_border_paints_one_solid_rect_per_dash() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "40px"), ("height", "40px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let child = single_child(&tree)?;
    let border_box = expected_rect(child)?;

    let painted = styles(&[
        ("border-width", "2px"),
        ("border-style", "dashed"),
        ("border-color", TOP_COLOR),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    // 40px side, 2px width: a 8px pitch fits five 6px dashes per side.
    assert_eq!(list.items.len(), 20);
    assert_eq!(builder.diagnostics().border_items, 20);

    let trees = PaintPropertyTrees::new();
    let hit = |x: f32, y: f32| hit_test(Point { x, y }, &list, &trees);
    // Five dashes of 6px with 2px gaps start at the corner.
    assert!(hit(border_box.x0 + 3.0, border_box.y0 + 1.0).is_ok_and(|hit| hit.is_some()));
    assert!(hit(border_box.x0 + 7.0, border_box.y0 + 1.0).is_ok_and(|hit| hit.is_none()));
    Ok(())
}

#[test]
fn collapsed_table_borders_are_counted_and_the_background_still_paints() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let table_style = styles(&[("display", "table"), ("border-collapse", "collapse")]);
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
    assert!(all.iter().any(|item| item.kind == FragmentKind::TableCell));

    // The collapsing model resolves borders across the grid, which the fragment
    // tree does not expose; a bordered cell must be counted, not painted with
    // its own full-width border.
    let painted = styles(&[
        ("border-collapse", "collapse"),
        ("border-width", "2px"),
        ("border-style", "solid"),
        ("border-color", TOP_COLOR),
        ("background-color", "rgb(9, 9, 9)"),
    ]);
    let map = style_map(&all, |_, fragment| {
        (fragment.kind == FragmentKind::TableCell).then(|| painted.clone())
    })?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(builder.diagnostics().collapsed_table_borders, 1);
    assert_eq!(builder.diagnostics().border_items, 0);
    assert_eq!(builder.diagnostics().background_items, 1);
    assert_eq!(list.items.len(), 1);
    assert!(matches!(
        list.items[0].kind,
        DisplayItemKind::SolidRect { .. }
    ));
    Ok(())
}

#[test]
fn missing_style_entries_paint_nothing_and_count_as_unstyled() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let all = fragments(&tree);
    let map = style_map(&all, |_, _| None)?;

    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(list.items.len(), 0);
    assert_eq!(builder.diagnostics().unstyled_fragments, all.len());
    assert_eq!(builder.diagnostics().border_items, 0);
    assert_eq!(builder.diagnostics().outline_items, 0);
    Ok(())
}
