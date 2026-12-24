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
use ae_raster::{Color, ColorSpace, CpuRasterizer, LinearColor, Point, Rect};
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
        | DisplayItemKind::FillGradient { .. }
        | DisplayItemKind::BackdropFilter { .. }
        | DisplayItemKind::GlyphRun(_)
        | DisplayItemKind::ClippedTextBackground { .. }
        | DisplayItemKind::AlphaMaskedGroup { .. }
        | DisplayItemKind::RepeatedImage { .. }
        | DisplayItemKind::Filtered(_)
        | DisplayItemKind::Image(_) => None,
    }
}

fn fill_bounds(item: &DisplayItem) -> Option<Rect> {
    match &item.kind {
        DisplayItemKind::FillPath { path, .. } | DisplayItemKind::FillGradient { path, .. } => {
            path.control_bounds()
        }
        DisplayItemKind::SolidRect { rect, .. }
        | DisplayItemKind::RepeatedImage { rect, .. }
        | DisplayItemKind::LinearGradientRect { rect, .. }
        | DisplayItemKind::BackdropFilter { rect, .. }
        | DisplayItemKind::AlphaMaskedGroup { bounds: rect, .. } => Some(*rect),
        DisplayItemKind::Image(tile) => Some(tile.rect),
        DisplayItemKind::GlyphRun(run)
        | DisplayItemKind::ClippedTextBackground { mask: run, .. } => {
            let _ = run;
            None
        }
        DisplayItemKind::Filtered(_) => None,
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
    // `groove` is now painted (R15); unknown style keyword stays counted and unpainted.
    let painted = styles(&[
        ("border-top-width", "4px"),
        ("border-top-style", "bogus-style"),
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
fn percentage_border_width_is_counted_not_approximated() -> TestResult {
    let root_style = styles(&[("padding", "0px"), ("height", "10px")]);
    let tree = layout_document(&root_style, Vec::new())?;
    let painted = styles(&[
        ("border-top-width", "10%"),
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

/// Builds a one-child document whose child box is `width`x`height`, paints it
/// with `painted` on the child (no image store: gradients must not need one),
/// and returns the list, the counts this suite asserts on, the child border
/// box, and the child's fragment border widths.
#[allow(clippy::type_complexity)]
fn gradient_document(
    painted: &ComputedStyle,
    width: u32,
    height: u32,
) -> Result<(ae_paint::DisplayList, (usize, usize, usize), Rect), String> {
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[
        ("display", "block"),
        ("width", &format!("{width}px")),
        ("height", &format!("{height}px")),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let border_box = expected_rect(single_child(&tree)?)?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let diagnostics = builder.diagnostics();
    Ok((
        list,
        (
            diagnostics.image_items,
            diagnostics.unresolved_images,
            diagnostics.background_items,
        ),
        border_box,
    ))
}

fn gradient_item(item: &DisplayItem) -> Option<(Rect, ae_raster::LinearGradient)> {
    match &item.kind {
        DisplayItemKind::LinearGradientRect { rect, gradient } => Some((*rect, *gradient)),
        _ => None,
    }
}

fn only_gradient(list: &ae_paint::DisplayList) -> Option<(Rect, ae_raster::LinearGradient)> {
    list.items.iter().find_map(gradient_item)
}

fn assert_close(actual: f32, expected: f32, what: &str) -> TestResult {
    if (actual - expected).abs() > 0.05 {
        return Err(format!("{what}: expected {expected}, got {actual}"));
    }
    Ok(())
}

#[test]
fn linear_gradient_135deg_geometry_on_220x80_box() -> TestResult {
    // Spec: CSS Images 3 §3.1.1 — 135deg points down-right; the line through
    // the center of a 220x80 box has length (|220| + |80|) * sin(135deg).
    let painted = styles(&[(
        "background-image",
        "linear-gradient(135deg, #ff5f6d, #ffc371)",
    )]);
    let (list, (image_items, unresolved, _), border_box) = gradient_document(&painted, 220, 80)?;
    assert_eq!(border_box.width(), 220.0);
    assert_eq!(border_box.height(), 80.0);
    let (rect, gradient) = only_gradient(&list).ok_or("no gradient item emitted")?;
    assert_eq!(rect, border_box, "gradient fills the padding box");
    assert_close(gradient.x0, 35.0, "start x")?;
    assert_close(gradient.y0, -35.0, "start y")?;
    assert_close(gradient.x1, 185.0, "end x")?;
    assert_close(gradient.y1, 115.0, "end y")?;
    assert_eq!(gradient.start_pos, 0.0, "first stop defaults to 0%");
    assert_eq!(gradient.end_pos, 1.0, "last stop defaults to 100%");
    assert_eq!(
        gradient.interpolation,
        ColorSpace::Srgb,
        "legacy hex colors default to encoded sRGB interpolation"
    );
    assert_eq!(image_items, 1);
    assert_eq!(unresolved, 0);
    Ok(())
}

#[test]
fn linear_gradient_corner_keyword_uses_magic_corners() -> TestResult {
    // Spec: CSS Images 3 §3.1.1 — `to right bottom` on a 200x100 box points
    // along (H, W); the endpoints are offset (±40, ±80) from the center.
    let painted = styles(&[(
        "background-image",
        "linear-gradient(to right bottom, black, white)",
    )]);
    let (list, (_, unresolved, _), _) = gradient_document(&painted, 200, 100)?;
    let (_, gradient) = only_gradient(&list).ok_or("no gradient item emitted")?;
    assert_close(gradient.x0, 60.0, "start x")?;
    assert_close(gradient.y0, -30.0, "start y")?;
    assert_close(gradient.x1, 140.0, "end x")?;
    assert_close(gradient.y1, 130.0, "end y")?;
    assert_eq!(unresolved, 0);
    Ok(())
}

#[test]
fn linear_gradient_stop_fixing_percentages_lengths_and_clamping() -> TestResult {
    // Spec: CSS Images 3 §3.2 — explicit percentages, px lengths measured
    // along the line, and a stop before its predecessor moves up to it.
    let cases: [(&str, f32, f32); 3] = [
        (
            "linear-gradient(to right, black 50%, lightgray 50%)",
            0.5,
            0.5,
        ),
        ("linear-gradient(to right, black 55px, white)", 0.25, 1.0),
        ("linear-gradient(to right, black 80%, white 20%)", 0.8, 0.8),
    ];
    for (value, start_pos, end_pos) in cases {
        let painted = styles(&[("background-image", value)]);
        let (list, (_, unresolved, _), _) = gradient_document(&painted, 220, 80)?;
        let (_, gradient) =
            only_gradient(&list).ok_or_else(|| format!("no gradient for {value}"))?;
        assert_eq!(gradient.start_pos, start_pos, "start_pos for {value}");
        assert_eq!(gradient.end_pos, end_pos, "end_pos for {value}");
        assert_eq!(unresolved, 0, "unresolved for {value}");
    }
    Ok(())
}

#[test]
fn linear_gradient_paints_over_background_color_in_order() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.2 — the color paints first, the image over it.
    let painted = styles(&[
        ("background-color", "rgb(255, 0, 0)"),
        ("background-image", "linear-gradient(black, white)"),
    ]);
    let (list, (image_items, unresolved, background_items), _) =
        gradient_document(&painted, 220, 80)?;
    assert_eq!(list.items.len(), 2);
    assert!(matches!(
        list.items[0].kind,
        DisplayItemKind::SolidRect { .. }
    ));
    assert!(gradient_item(&list.items[1]).is_some());
    assert_eq!((background_items, image_items, unresolved), (1, 1, 0));
    Ok(())
}

#[test]
fn linear_gradient_on_rounded_box_emits_fill_gradient() -> TestResult {
    // Rounded boxes lower gradients through DisplayItemKind::FillGradient
    // with the rounded corner path (CSS Backgrounds 3 §5.5).
    let painted = styles(&[
        ("background-image", "linear-gradient(red, blue)"),
        ("border-radius", "14px"),
    ]);
    let (list, (image_items, unresolved, _), _) = gradient_document(&painted, 220, 80)?;
    assert_eq!(image_items, 1);
    assert_eq!(unresolved, 0);
    assert!(matches!(
        list.items.last().map(|item| &item.kind),
        Some(DisplayItemKind::FillGradient { .. })
    ));
    Ok(())
}

#[test]
fn multi_layer_radial_conic_oklab_and_multi_stop_gradients_resolve() -> TestResult {
    let supported = [
        (
            "linear-gradient(red, blue), linear-gradient(green, yellow)",
            2,
        ),
        ("repeating-linear-gradient(red 0px, blue 20px)", 1),
        ("radial-gradient(red, blue)", 1),
        ("radial-gradient(42% 38% at 50% 30%, #2f5bff, #0000 72%)", 1),
        ("conic-gradient(from 45deg, red, yellow, blue)", 1),
        (
            "linear-gradient(#92d2ff 0%, #4a95ff 30%, #2a6dff 62%, #1650f2 100%)",
            1,
        ),
        ("linear-gradient(red calc(10px), blue)", 1),
        ("linear-gradient(to right in oklab, red, blue)", 1),
        ("linear-gradient(color(srgb 1 0 0), blue)", 1),
        ("linear-gradient(rgb(from red r g b), blue)", 1),
    ];
    for (value, expected_items) in supported {
        let painted = styles(&[("background-image", value)]);
        let (list, (image_items, unresolved, _), _) = gradient_document(&painted, 220, 80)?;
        assert_eq!(image_items, expected_items, "image_items for {value}");
        assert_eq!(unresolved, 0, "unresolved count for {value}");
        assert!(
            list.items.iter().any(|item| matches!(
                item.kind,
                DisplayItemKind::FillGradient { .. } | DisplayItemKind::LinearGradientRect { .. }
            )),
            "expected gradient item for {value}"
        );
    }

    for invalid in [
        "linear-gradient(red)",
        "linear-gradient(to nowhere, red, blue)",
    ] {
        let painted = styles(&[("background-image", invalid)]);
        let (list, (image_items, unresolved, _), _) = gradient_document(&painted, 220, 80)?;
        assert!(
            only_gradient(&list).is_none(),
            "gradient painted for {invalid}"
        );
        assert_eq!(image_items, 0, "image_items for {invalid}");
        assert_eq!(unresolved, 1, "unresolved count for {invalid}");
    }
    Ok(())
}

#[test]
fn linear_gradient_explicit_interpolation_spaces() -> TestResult {
    // Spec: CSS Images 4 §3.5 — an explicit method overrides the default.
    let painted = styles(&[(
        "background-image",
        "linear-gradient(to right in srgb-linear, rgb(255, 0, 0), rgb(0, 255, 0))",
    )]);
    let (list, _, _) = gradient_document(&painted, 220, 80)?;
    let (_, gradient) = only_gradient(&list).ok_or("no gradient item emitted")?;
    assert_eq!(gradient.interpolation, ColorSpace::LinearSrgb);

    let painted = styles(&[(
        "background-image",
        "linear-gradient(to right in srgb, rgb(255, 0, 0), rgb(0, 255, 0))",
    )]);
    let (list, _, _) = gradient_document(&painted, 220, 80)?;
    let (_, gradient) = only_gradient(&list).ok_or("no gradient item emitted")?;
    assert_eq!(gradient.interpolation, ColorSpace::Srgb);
    Ok(())
}

#[test]
fn linear_gradient_fills_the_padding_box_inside_borders() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.9 — the gradient is sized to the padding
    // box, inset by the border widths layout resolved.
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "60px"),
        ("border-top-width", "10px"),
        ("border-right-width", "10px"),
        ("border-bottom-width", "10px"),
        ("border-left-width", "10px"),
        ("border-top-style", "solid"),
        ("border-right-style", "solid"),
        ("border-bottom-style", "solid"),
        ("border-left-style", "solid"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let painted = styles(&[
        (
            "background-image",
            "linear-gradient(to right, black, white)",
        ),
        ("border-width", "10px"),
        ("border-style", "solid"),
    ]);
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let list = build_display_list(&tree, &map);
    let (gradient_rect, _) = only_gradient(&list).ok_or("no gradient item emitted")?;
    assert_eq!(gradient_rect, rect(10.0, 10.0, 110.0, 70.0)?);
    Ok(())
}

#[test]
fn mixed_url_and_gradient_layers_paint_gradients_even_when_url_fails() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.2 — each comma-separated layer is independent:
    // an unresolvable `url()` increments `unresolved_images`, while sibling
    // gradient layers in the same `background-image` list still paint.
    use std::sync::Arc;
    let store = ae_paint::ImagePaintStore {
        resolve_url: Some(Arc::new(|_| None)),
        ..ae_paint::ImagePaintStore::default()
    };
    let single = styles(&[("background-image", "url(pic.png)")]);
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "20px"), ("height", "20px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| single.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert!(only_gradient(&list).is_none());
    assert_eq!(builder.diagnostics().unresolved_images, 1);
    assert_eq!(builder.diagnostics().image_items, 0);

    for value in [
        "url(pic.png), linear-gradient(red, blue)",
        "linear-gradient(red, blue), url(pic.png)",
    ] {
        let painted = styles(&[("background-image", value)]);
        let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
        let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
        let list = builder.build();
        assert!(
            only_gradient(&list).is_some(),
            "gradient should still paint for {value}"
        );
        assert_eq!(builder.diagnostics().unresolved_images, 1, "for {value}");
        assert_eq!(builder.diagnostics().image_items, 1, "for {value}");
    }
    // Without any image store the URL path stays silent, as before.
    let painted = styles(&[("background-image", "url(pic.png)")]);
    let (_, (_, unresolved, _), _) = gradient_document(&painted, 20, 20)?;
    assert_eq!(unresolved, 0);
    Ok(())
}

#[test]
fn mask_image_tints_background_color_with_mask_alpha() -> TestResult {
    let mut by_url = HashMap::new();
    let mask = ae_raster::Image::new(2, 1, vec![0, 0, 0, 255, 0, 0, 0, 0])
        .map_err(|err| err.to_string())?;
    by_url.insert("icon.svg".to_owned(), Arc::new(mask));
    let store = ae_paint::ImagePaintStore {
        by_url,
        resolve_url: Some(Arc::new(|u| Some(u.to_owned()))),
        ..ae_paint::ImagePaintStore::default()
    };
    let masked = styles(&[
        ("display", "block"),
        ("width", "16px"),
        ("height", "16px"),
        ("background-color", "rgb(255, 0, 0)"),
        ("mask-image", "url(icon.svg)"),
    ]);
    let root_style = styles(&[("padding", "0px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&masked, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| masked.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert_eq!(builder.diagnostics().image_items, 1);
    let tile = list
        .items
        .iter()
        .find_map(|item| match &item.kind {
            DisplayItemKind::Image(tile) => Some(tile),
            _ => None,
        })
        .ok_or("expected masked ImageTile")?;
    assert_eq!(tile.image.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(tile.image.pixel(1, 0), Some([255, 0, 0, 0]));
    Ok(())
}

#[test]
fn linear_gradient_mask_image_modulates_background_alpha() -> TestResult {
    let masked = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "20px"),
        ("background-color", "rgb(255, 255, 255)"),
        ("mask-image", "linear-gradient(90deg, #0000, #000 75%)"),
    ]);
    let root_style = styles(&[("padding", "0px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&masked, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| masked.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    let gradient = list
        .items
        .iter()
        .find_map(|item| match &item.kind {
            DisplayItemKind::LinearGradientRect { gradient, .. } => Some(gradient),
            _ => None,
        })
        .ok_or("expected LinearGradientRect for gradient mask-image")?;
    assert!((gradient.start_color.a - 0.0).abs() < 1e-6);
    assert!((gradient.end_color.a - 1.0).abs() < 1e-6);
    assert!((gradient.start_color.r - 1.0).abs() < 1e-6);
    assert!((gradient.end_pos - 0.75).abs() < 1e-6);
    Ok(())
}

#[test]
fn rasterize_svg_draws_renders_path_fill_and_stroke() -> TestResult {
    let nodes = [ae_layout::SvgNode::new(
        "path",
        &[
            ("d", "M4 12 L20 12"),
            ("fill", "none"),
            ("stroke", "rgb(0, 128, 255)"),
            ("stroke-width", "4"),
            ("stroke-linecap", "round"),
        ],
        &[],
    )];
    let svg = ae_layout::SvgNode::new("svg", &[("viewBox", "0 0 24 24")], &nodes);
    let draws = ae_layout::collect_svg_node_draws(&svg, 24.0, 24.0, Rgba::BLACK);
    let img = ae_paint::rasterize_svg_draws(24, 24, &draws).ok_or("rasterize failed")?;
    let center = img.pixel(12, 12).ok_or("missing center pixel")?;
    assert!(
        center[3] > 200,
        "expected opaque stroke pixel, got {center:?}"
    );
    assert!(
        center[2] > center[0],
        "expected blue stroke pixel, got {center:?}"
    );
    // Also verify closed subpaths render an opaque ring with a hollow interior.
    let closed_nodes = [ae_layout::SvgNode::new(
        "rect",
        &[
            ("x", "4"),
            ("y", "4"),
            ("width", "16"),
            ("height", "16"),
            ("fill", "none"),
            ("stroke", "rgb(255, 0, 0)"),
            ("stroke-width", "4"),
        ],
        &[],
    )];
    let closed_svg = ae_layout::SvgNode::new("svg", &[("viewBox", "0 0 24 24")], &closed_nodes);
    let closed_draws = ae_layout::collect_svg_node_draws(&closed_svg, 24.0, 24.0, Rgba::BLACK);
    let closed_img =
        ae_paint::rasterize_svg_draws(24, 24, &closed_draws).ok_or("closed rasterize failed")?;
    let edge = closed_img.pixel(4, 12).ok_or("missing edge pixel")?;
    let hollow = closed_img.pixel(12, 12).ok_or("missing hollow pixel")?;
    assert!(edge[3] > 200, "expected opaque closed stroke, got {edge:?}");
    assert_eq!(hollow[3], 0, "expected hollow interior, got {hollow:?}");
    Ok(())
}

#[test]
fn filtered_svg_content_is_hit_testable() -> TestResult {
    // Spec: Filter Effects 1 §5 and SVG 2 §9.4.3. A filtered group is one
    // display item; its output stays pickable over the area the filter draws.
    let slot = ae_base::NodeSlot::new(7, 1);
    let root_style = styles(&[("padding", "0px")]);
    let child_style = styles(&[("display", "block"), ("width", "40px"), ("height", "40px")]);
    let child = ElementNode {
        node: Some(slot),
        first_line: None,
        marker: None,
        name: "svg",
        style: &child_style,
        children: Vec::new(),
    };
    let tree = layout_document(&root_style, vec![Node::Element(child)])?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| child_style.clone()))?;

    let filter_children = [ae_layout::SvgNode::new("feOffset", &[], &[])];
    let filter = ae_layout::SvgNode::new(
        "filter",
        &[
            ("id", "f"),
            ("filterUnits", "userSpaceOnUse"),
            ("x", "0"),
            ("y", "0"),
            ("width", "30"),
            ("height", "20"),
        ],
        &filter_children,
    );
    let defs_children = [filter];
    let defs = ae_layout::SvgNode::new("defs", &[], &defs_children);
    let shape = ae_layout::SvgNode::new(
        "rect",
        &[
            ("width", "30"),
            ("height", "20"),
            ("fill", "green"),
            ("filter", "url(#f)"),
        ],
        &[],
    );
    let root_children = [defs, shape];
    let svg = ae_layout::SvgNode::new("svg", &[("width", "40"), ("height", "40")], &root_children);
    let draws = ae_layout::collect_svg_node_draws(&svg, 40.0, 40.0, Rgba::BLACK);
    let mut store = ae_paint::ImagePaintStore::default();
    store.svg.insert(slot, draws);
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert!(
        list.items
            .iter()
            .any(|item| matches!(item.kind, DisplayItemKind::Filtered(_))),
        "expected a filtered display item"
    );
    let hit = |x: f32, y: f32| hit_test(Point { x, y }, &list, builder.properties());
    let inside = hit(15.0, 10.0)
        .map_err(|err| err.to_string())?
        .ok_or("filtered content is not hit")?;
    assert!(matches!(
        list.items[inside.item_index].kind,
        DisplayItemKind::Filtered(_)
    ));
    assert_eq!(inside.node, fragment_slot(1));
    let beside = hit(35.0, 10.0).map_err(|err| err.to_string())?;
    assert!(beside.is_none(), "outside the filter region is not hit");
    Ok(())
}

#[test]
fn mixed_gradient_and_url_background_with_cover_and_no_repeat_emits_both_in_order() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.2 — layers paint bottommost-last to topmost-first;
    // a `linear-gradient(...)` overlay over a `url(...)` with `no-repeat`, `cover`,
    // and `center` emits the sized/positioned Image followed by the gradient above it.
    use std::sync::Arc;
    let mut by_url = HashMap::new();
    let img = ae_raster::Image::new(20, 10, vec![0; 20 * 10 * 4]).map_err(|e| e.to_string())?;
    by_url.insert("banner.jpg".to_owned(), Arc::new(img));
    let store = ae_paint::ImagePaintStore {
        by_url,
        resolve_url: Some(Arc::new(|u| Some(u.to_owned()))),
        ..ae_paint::ImagePaintStore::default()
    };
    let painted = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
        (
            "background-image",
            "linear-gradient(rgba(0, 0, 0, 0.5), rgba(0, 0, 0, 0.5)), url(banner.jpg)",
        ),
        ("background-repeat", "no-repeat"),
        ("background-size", "cover"),
        ("background-position", "center"),
    ]);
    let root_style = styles(&[("padding", "0px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&painted, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| painted.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert_eq!(builder.diagnostics().unresolved_images, 0);
    assert_eq!(builder.diagnostics().image_items, 2);
    // `cover` on 20x10 into 100x100 scales to 200x100 centered at (-50, 0)..(150, 100).
    let DisplayItemKind::Image(tile) = &list.items[0].kind else {
        return Err(format!(
            "expected bottom Image layer, got {:?}",
            list.items[0].kind
        ));
    };
    assert_close(tile.rect.x0, -50.0, "cover x0")?;
    assert_close(tile.rect.x1, 150.0, "cover x1")?;
    assert_close(tile.rect.y0, 0.0, "cover y0")?;
    assert_close(tile.rect.y1, 100.0, "cover y1")?;
    assert!(
        list.items[0].clip.is_some(),
        "overflowing cover tile must clip to box"
    );
    assert!(
        matches!(
            list.items[1].kind,
            DisplayItemKind::LinearGradientRect { .. }
        ),
        "gradient overlay paints on top of url() layer"
    );
    Ok(())
}

#[test]
fn background_clip_text_emits_clipped_text_background_for_block_and_inline() -> TestResult {
    let root_style = styles(&[("padding", "0px")]);
    let block_style = styles(&[
        ("display", "block"),
        ("width", "120px"),
        ("height", "40px"),
        ("font-size", "24px"),
        ("color", "rgba(0, 0, 0, 0)"),
        ("background-clip", "text"),
        (
            "background-image",
            "linear-gradient(90deg, rgb(255, 0, 0), rgb(0, 0, 255))",
        ),
    ]);
    let text_style = styles(&[("font-size", "24px"), ("color", "rgba(0, 0, 0, 0)")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&block_style, vec![Node::Text("HI")]))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, frag| match index {
        1 => Some(block_style.clone()),
        _ if matches!(frag.kind, FragmentKind::Text) => Some(text_style.clone()),
        _ => None,
    })?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    assert_eq!(builder.diagnostics().unresolved_backgrounds, 0);
    let clipped = list
        .items
        .iter()
        .find_map(|item| match &item.kind {
            DisplayItemKind::ClippedTextBackground { layers, mask } => Some((layers, mask)),
            _ => None,
        })
        .ok_or("expected ClippedTextBackground item for background-clip: text")?;
    assert!(
        clipped
            .0
            .iter()
            .any(|kind| matches!(kind, DisplayItemKind::LinearGradientRect { .. })),
        "expected LinearGradientRect layer inside ClippedTextBackground"
    );
    assert_ne!(clipped.1.glyphs.len(), 0);
    Ok(())
}

#[test]
fn mask_shorthand_position_size_no_repeat_places_proportional_tile() -> TestResult {
    // Spec: CSS Masking 1 §§7.4–7.9 — `mask: none 50%/calc(100% - 16px) no-repeat`
    // combined with `-webkit-mask-image: url(...)` preserves intrinsic aspect ratio
    // and centers the tile inside the element box instead of stretching to full height.
    let mut by_url = HashMap::new();
    let mask =
        ae_raster::Image::new(4, 3, [0, 0, 0, 255].repeat(12)).map_err(|err| err.to_string())?;
    by_url.insert("discord.svg".to_owned(), Arc::new(mask));
    let store = ae_paint::ImagePaintStore {
        by_url,
        resolve_url: Some(Arc::new(|u| Some(u.to_owned()))),
        ..ae_paint::ImagePaintStore::default()
    };
    let masked = styles(&[
        ("display", "block"),
        ("width", "36px"),
        ("height", "60px"),
        ("background-color", "rgb(100, 100, 100)"),
        ("mask", "none 50%/calc(100% - 16px) no-repeat"),
        ("-webkit-mask-image", "url(discord.svg)"),
    ]);
    let root_style = styles(&[("padding", "0px")]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&masked, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| masked.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert_eq!(builder.diagnostics().image_items, 1);
    let tile = list
        .items
        .iter()
        .find_map(|item| match &item.kind {
            DisplayItemKind::Image(tile) => Some(tile),
            _ => None,
        })
        .ok_or("expected masked ImageTile")?;
    // calc(100% - 16px) = 20px wide; 4:3 intrinsic -> 15px tall; centered in 36x60 -> (8, 22.5).
    assert!(
        (f64::from(tile.rect.x0) - 8.0).abs() < 0.05,
        "x0={}",
        tile.rect.x0
    );
    assert!(
        (f64::from(tile.rect.y0) - 22.5).abs() < 0.05,
        "y0={}",
        tile.rect.y0
    );
    assert!(
        (f64::from(tile.rect.x1 - tile.rect.x0) - 20.0).abs() < 0.05,
        "w={}",
        tile.rect.x1 - tile.rect.x0
    );
    assert!(
        (f64::from(tile.rect.y1 - tile.rect.y0) - 15.0).abs() < 0.05,
        "h={}",
        tile.rect.y1 - tile.rect.y0
    );
    Ok(())
}

#[test]
fn mask_repeat_handles_extreme_position_and_tiny_size_without_hanging() -> TestResult {
    let mut by_url = HashMap::new();
    let mask =
        ae_raster::Image::new(2, 2, [0, 0, 0, 255].repeat(4)).map_err(|err| err.to_string())?;
    by_url.insert("tile.svg".to_owned(), Arc::new(mask));
    let store = ae_paint::ImagePaintStore {
        by_url,
        resolve_url: Some(Arc::new(|u| Some(u.to_owned()))),
        ..ae_paint::ImagePaintStore::default()
    };
    let root_style = styles(&[("padding", "0px")]);
    for extra in [
        [
            ("mask-position", "1e20px -1e20px"),
            ("mask-size", "10px 10px"),
        ],
        [
            ("mask-position", "-1e20px 1e20px"),
            ("mask-size", "1e-12px 1e-12px"),
        ],
    ] {
        let masked = styles(&[
            ("display", "block"),
            ("width", "40px"),
            ("height", "40px"),
            ("background-color", "rgb(0, 128, 255)"),
            ("mask-image", "url(tile.svg)"),
            ("mask-repeat", "repeat"),
            extra[0],
            extra[1],
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&masked, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| (index == 1).then(|| masked.clone()))?;
        let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
        let _list = builder.build();
        assert!(builder.diagnostics().image_items <= 256);
    }
    Ok(())
}

#[test]
fn background_clip_padding_box_and_content_box_inset_painted_rect() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.7 — `background-clip: padding-box` insets by
    // border widths and `background-clip: content-box` insets by border + padding.
    let root_style = styles(&[("padding", "0px")]);
    for (clip_kw, expected_inset) in [("padding-box", 4.0_f32), ("content-box", 10.0_f32)] {
        let box_style = styles(&[
            ("display", "block"),
            ("box-sizing", "border-box"),
            ("width", "100px"),
            ("height", "50px"),
            ("border-top-width", "4px"),
            ("border-right-width", "4px"),
            ("border-bottom-width", "4px"),
            ("border-left-width", "4px"),
            ("border-top-style", "solid"),
            ("border-right-style", "solid"),
            ("border-bottom-style", "solid"),
            ("border-left-style", "solid"),
            ("padding-top", "6px"),
            ("padding-right", "6px"),
            ("padding-bottom", "6px"),
            ("padding-left", "6px"),
            ("background-color", "rgb(248, 109, 96)"),
            ("background-clip", clip_kw),
        ]);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&box_style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| (index == 1).then(|| box_style.clone()))?;
        let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        assert_eq!(builder.diagnostics().unresolved_backgrounds, 0);
        let bg = list
            .items
            .iter()
            .find_map(|item| match &item.kind {
                DisplayItemKind::SolidRect { rect, .. } => Some(*rect),
                _ => None,
            })
            .ok_or("expected SolidRect background")?;
        assert!(
            (bg.x0 - expected_inset).abs() < 0.05,
            "{clip_kw}: x0={}",
            bg.x0
        );
        assert!(
            (bg.y0 - expected_inset).abs() < 0.05,
            "{clip_kw}: y0={}",
            bg.y0
        );
        assert!(
            (bg.x1 - (100.0 - expected_inset)).abs() < 0.05,
            "{clip_kw}: x1={}",
            bg.x1
        );
        assert!(
            (bg.y1 - (50.0 - expected_inset)).abs() < 0.05,
            "{clip_kw}: y1={}",
            bg.y1
        );
    }
    Ok(())
}

#[test]
fn background_origin_moves_the_area_and_clip_bounds_the_painted_layer() -> TestResult {
    // Spec: CSS Backgrounds 3 §3.7 — `background-origin` selects the
    // positioning area (default `padding-box`), so `content-box` sizes and
    // positions the layer inside the content box; §3.8 — `background-clip`
    // selects the painting area (default `border-box`), so `padding-box` adds
    // a clip that hides the border strip even without a radius.
    let root_style = styles(&[("padding", "0px")]);
    let box_style = |origin: &str, clip: &str| {
        styles(&[
            ("display", "block"),
            ("box-sizing", "border-box"),
            ("width", "100px"),
            ("height", "50px"),
            ("border-top-width", "4px"),
            ("border-right-width", "4px"),
            ("border-bottom-width", "4px"),
            ("border-left-width", "4px"),
            ("border-top-style", "solid"),
            ("border-right-style", "solid"),
            ("border-bottom-style", "solid"),
            ("border-left-style", "solid"),
            ("padding-top", "6px"),
            ("padding-right", "6px"),
            ("padding-bottom", "6px"),
            ("padding-left", "6px"),
            (
                "background-image",
                "linear-gradient(90deg, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            ("background-size", "100% 100%"),
            ("background-repeat", "no-repeat"),
            ("background-origin", origin),
            ("background-clip", clip),
        ])
    };
    // A layer whose positioning area differs from its painting area needs a
    // clip; when both are the same box and there is no radius, it does not.
    for (origin, clip, expected_rect, clipped) in [
        (
            "content-box",
            "border-box",
            (10.0_f32, 10.0, 90.0, 40.0),
            true,
        ),
        ("padding-box", "padding-box", (4.0, 4.0, 96.0, 46.0), false),
    ] {
        let style = box_style(origin, clip);
        let tree = layout_document(
            &root_style,
            vec![Node::Element(element(&style, Vec::new()))],
        )?;
        let all = fragments(&tree);
        let map = style_map(&all, |index, _| (index == 1).then(|| style.clone()))?;
        let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
        let list = builder.build();
        assert_eq!(builder.diagnostics().unresolved_images, 0);
        let (item, rect) = list
            .items
            .iter()
            .find_map(|item| match &item.kind {
                DisplayItemKind::LinearGradientRect { rect, .. } => Some((item, *rect)),
                _ => None,
            })
            .ok_or("expected gradient layer")?;
        let (x0, y0, x1, y1) = expected_rect;
        for (label, actual, expected) in [
            ("x0", rect.x0, x0),
            ("y0", rect.y0, y0),
            ("x1", rect.x1, x1),
            ("y1", rect.y1, y1),
        ] {
            assert!(
                (actual - expected).abs() < 0.05,
                "{origin}/{clip}: {label}={actual}"
            );
        }
        assert_eq!(item.clip.is_some(), clipped, "{origin}/{clip}: clip");
    }
    Ok(())
}

#[test]
fn border_width_radius_and_outline_offset_resolve_rem_and_math_functions() -> TestResult {
    // Spec: CSS Backgrounds 3 §4.3 & §5.1, CSS UI 4 §4.4, CSS Values 4 §6 & §10 —
    // relative lengths (`rem`, `em`) and math functions (`max()`, `calc()`) must
    // resolve for borders, border-radius, and outline-offset.
    let root_style = styles(&[("padding", "0px")]);
    let mut box_style = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "30px"),
        ("border", "max(1px, 0.125rem) solid rgb(255, 0, 0)"),
        ("border-radius", "0.375rem"),
        ("outline", "0.125rem solid rgb(0, 0, 255)"),
        ("outline-offset", "-0.125rem"),
    ]);
    box_style.root_font_size_px = Some(16.0);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&box_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| box_style.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(builder.diagnostics().unresolved_borders, 0);
    assert_eq!(builder.diagnostics().unresolved_border_radii, 0);
    assert_eq!(builder.diagnostics().unresolved_outlines, 0);
    assert_eq!(builder.diagnostics().border_items, 1);
    assert_eq!(builder.diagnostics().outline_items, 1);

    let image = rasterize(&list)?;
    // Rounded top-left corner at (0, 0) stays transparent (radius = 6px).
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]));
    // Top border edge is painted at (20, 0) (outline offset -2px + width 2px overlaps it in blue).
    assert_eq!(image.pixel(20, 0), Some([0, 0, 255, 255]));
    Ok(())
}

#[test]
fn partial_single_color_rounded_border_paints_rounded_ring() -> TestResult {
    // Spec: CSS Backgrounds 3 §4.4 & §5.2 — partial single-color solid borders
    // (e.g. top/left/right with bottom: none) with `border-radius` paint cleanly
    // as a rounded ring without dropping the border.
    let root_style = styles(&[("padding", "0px")]);
    let box_style = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "30px"),
        ("border-top-width", "2px"),
        ("border-right-width", "2px"),
        ("border-left-width", "2px"),
        ("border-top-style", "solid"),
        ("border-right-style", "solid"),
        ("border-left-style", "solid"),
        ("border-top-color", "rgb(0, 128, 0)"),
        ("border-right-color", "rgb(0, 128, 0)"),
        ("border-left-color", "rgb(0, 128, 0)"),
        ("border-radius", "6px"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&box_style, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| box_style.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();

    assert_eq!(builder.diagnostics().unsupported_radius_borders, 0);
    assert_eq!(builder.diagnostics().border_items, 1);

    let image = rasterize(&list)?;
    // Top-left corner (0, 0) is rounded away; top, left, and right edges paint green;
    // unbordered bottom edge (y = 31 on 44x32 border box) stays transparent.
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]));
    assert_eq!(image.pixel(20, 0), Some([0, 128, 0, 255]));
    assert_eq!(image.pixel(0, 15), Some([0, 128, 0, 255]));
    assert_eq!(image.pixel(43, 15), Some([0, 128, 0, 255]));
    assert_eq!(image.pixel(20, 31), Some([0, 0, 0, 0]));
    Ok(())
}

#[test]
fn mask_image_modulates_gradient_background_and_hides_when_unloaded() -> TestResult {
    // Spec: CSS Masking 1 §§5, 7.4–7.9 — `mask-image: url(...)` modulates gradient
    // backgrounds (honoring `mask-size`/`mask-repeat`), and an unloaded mask URL
    // must not leak an unmasked gradient fill.
    let root_style = styles(&[("padding", "0px")]);
    // 2x1 mask tile: left pixel opaque, right pixel transparent.
    let mask = ae_raster::Image::new(2, 1, vec![255, 255, 255, 255, 0, 0, 0, 0])
        .map_err(|err| err.to_string())?;
    let mut store = ae_paint::ImagePaintStore {
        resolve_url: Some(std::sync::Arc::new(|raw| {
            (raw == "stripe.svg").then(|| "stripe.svg".to_owned())
        })),
        ..Default::default()
    };
    store
        .by_url
        .insert("stripe.svg".to_owned(), std::sync::Arc::new(mask));

    let masked_grad = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "20px"),
        (
            "background-image",
            "linear-gradient(90deg, rgb(255, 0, 0), rgb(0, 0, 255))",
        ),
        ("mask-image", "url(stripe.svg)"),
        ("mask-size", "20px 20px"),
        ("mask-repeat", "repeat"),
    ]);
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&masked_grad, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| masked_grad.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::with_images(&tree, &map, &store);
    let list = builder.build();
    assert_eq!(builder.diagnostics().unresolved_images, 0);
    let image = rasterize(&list)?;
    // Tile 0: x=0..10 opaque red-ish, x=10..20 masked transparent; Tile 1: x=20..30 opaque blue-ish, x=30..40 transparent.
    let p_opaque_left = image.pixel(2, 10).ok_or("pixel out of bounds")?;
    let p_masked_mid = image.pixel(15, 10).ok_or("pixel out of bounds")?;
    let p_opaque_right = image.pixel(25, 10).ok_or("pixel out of bounds")?;
    let p_masked_right = image.pixel(35, 10).ok_or("pixel out of bounds")?;
    assert!(p_opaque_left[3] > 200 && p_opaque_left[0] > 150);
    assert_eq!(p_masked_mid[3], 0);
    assert!(p_opaque_right[3] > 200 && p_opaque_right[2] > 100);
    assert_eq!(p_masked_right[3], 0);

    // Unloaded mask URL must not leak unmasked gradient pixels.
    let unloaded_grad = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "20px"),
        (
            "background-image",
            "conic-gradient(from 0deg, rgb(255, 0, 255), rgb(0, 255, 255))",
        ),
        ("mask-image", "url(missing.svg)"),
    ]);
    let tree2 = layout_document(
        &root_style,
        vec![Node::Element(element(&unloaded_grad, Vec::new()))],
    )?;
    let all2 = fragments(&tree2);
    let map2 = style_map(&all2, |index, _| {
        (index == 1).then(|| unloaded_grad.clone())
    })?;
    let mut builder2 = ae_paint::DisplayListBuilder::with_images(&tree2, &map2, &store);
    let list2 = builder2.build();
    assert_eq!(builder2.diagnostics().unresolved_images, 1);
    let image2 = rasterize(&list2)?;
    assert_eq!(image2.pixel(20, 10), Some([0, 0, 0, 0]));
    Ok(())
}

#[test]
fn unspaced_gradient_stops_after_var_substitution_and_isolation_stacking_context() -> TestResult {
    // Spec: CSS Syntax 3 §5.3 & CSS Images 3 §3.4 — adjacent non-whitespace tokens
    // such as `#0ae448` followed immediately by `20.74%` (produced by minified
    // `var(--color)20.74%` or `rgb(10,228,72)20%`) must parse as distinct stop components.
    let root_style = styles(&[("padding", "0px")]);
    let mut grad_box = styles(&[("display", "block"), ("width", "40px"), ("height", "20px")]);
    grad_box.properties.insert(
        "background-image",
        ae_style::computed::PropertyValue::Tokens(vec![ae_css::ComponentValue::Function {
            name: "linear-gradient".to_owned(),
            value: vec![
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Dimension {
                    value: 90.0,
                    int_value: Some(90),
                    unit: "deg".to_owned(),
                    has_sign: false,
                }),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Comma),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Hash {
                    value: "0ae448".to_owned(),
                    is_id: false,
                }),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Percentage {
                    value: 20.0,
                    has_sign: false,
                }),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Comma),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Hash {
                    value: "abff84".to_owned(),
                    is_id: false,
                }),
                ae_css::ComponentValue::PreservedToken(ae_css::Token::Percentage {
                    value: 80.0,
                    has_sign: false,
                }),
            ],
        }]),
    );
    let tree = layout_document(
        &root_style,
        vec![Node::Element(element(&grad_box, Vec::new()))],
    )?;
    let all = fragments(&tree);
    let map = style_map(&all, |index, _| (index == 1).then(|| grad_box.clone()))?;
    let mut builder = ae_paint::DisplayListBuilder::new(&tree, &map);
    let list = builder.build();
    assert_eq!(builder.diagnostics().unresolved_images, 0);
    let image = rasterize(&list)?;
    let px = image.pixel(4, 10).ok_or("pixel out of bounds")?;
    assert!(
        px[1] > 200 && px[3] == 255,
        "expected green gradient pixel, got {px:?}"
    );

    // Spec: CSS Compositing 1 §3.1 — `isolation: isolate` establishes a stacking
    // context, trapping a `z-index: -1` descendant above the isolated container's
    // own background rather than behind an outer ancestor's background.
    let outer = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "20px"),
        ("background-color", "rgb(0, 0, 255)"),
    ]);
    let isolated = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "20px"),
        ("isolation", "isolate"),
    ]);
    let neg_child = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("z-index", "-1"),
        ("width", "40px"),
        ("height", "20px"),
        ("background-color", "rgb(0, 200, 0)"),
    ]);
    let iso_tree = layout_document(
        &outer,
        vec![Node::Element(element(
            &isolated,
            vec![Node::Element(element(&neg_child, Vec::new()))],
        ))],
    )?;
    let iso_frags = fragments(&iso_tree);
    let iso_map = style_map(&iso_frags, |index, _| match index {
        0 => Some(outer.clone()),
        1 => Some(isolated.clone()),
        2 => Some(neg_child.clone()),
        _ => None,
    })?;
    let mut iso_builder = ae_paint::DisplayListBuilder::new(&iso_tree, &iso_map);
    let iso_list = iso_builder.build();
    let iso_img = rasterize(&iso_list)?;
    assert_eq!(iso_img.pixel(10, 10), Some([0, 200, 0, 255]));
    Ok(())
}

#[test]
fn svg_radial_and_object_bounding_box_linear_gradients_rasterize_across_shape() -> TestResult {
    // Spec: SVG 2 §13.2.2–§13.2.3 — `objectBoundingBox` `<linearGradient>` spans
    // the full shape width (not 0..1px), and `<radialGradient>` paints center-to-edge.
    use ae_css::color::Rgba;
    use ae_layout::{SvgNode, collect_svg_node_draws};

    let l0 = SvgNode::new("stop", &[("offset", "0%"), ("stop-color", "#ff0000")], &[]);
    let l1 = SvgNode::new(
        "stop",
        &[("offset", "100%"), ("stop-color", "#0000ff")],
        &[],
    );
    let l_stops = [l0, l1];
    let lin = SvgNode::new("linearGradient", &[("id", "lg")], &l_stops);
    let r0 = SvgNode::new(
        "stop",
        &[("offset", "0%"), ("style", "stop-color: currentColor")],
        &[],
    );
    let r1 = SvgNode::new(
        "stop",
        &[("offset", "100%"), ("stop-color", "#000000")],
        &[],
    );
    let r_stops = [r0, r1];
    let rad = SvgNode::new("radialGradient", &[("id", "rg")], &r_stops);
    let def_children = [lin, rad];
    let defs = SvgNode::new("defs", &[], &def_children);
    let top_rect = SvgNode::new(
        "rect",
        &[
            ("x", "0"),
            ("y", "0"),
            ("width", "40"),
            ("height", "20"),
            ("fill", "url(#lg)"),
        ],
        &[],
    );
    let bot_rect = SvgNode::new(
        "rect",
        &[
            ("x", "0"),
            ("y", "20"),
            ("width", "40"),
            ("height", "20"),
            ("style", "fill: url(#rg)"),
        ],
        &[],
    );
    let children = [defs, top_rect, bot_rect];
    let svg = SvgNode::new("svg", &[("viewBox", "0 0 40 40")], &children);
    let draws = collect_svg_node_draws(&svg, 40.0, 40.0, Rgba::new(0.0, 1.0, 0.0, 1.0));
    let image = ae_paint::rasterize_svg_draws(40, 40, &draws).ok_or("rasterize svg")?;

    // Linear gradient spans 0..40px: left pixel is red, right pixel is blue.
    let left = image.pixel(2, 10).ok_or("left pixel")?;
    let right = image.pixel(38, 10).ok_or("right pixel")?;
    assert!(
        left[0] > 200 && left[2] < 50,
        "expected red left, got {left:?}"
    );
    assert!(
        right[2] > 200 && right[0] < 50,
        "expected blue right, got {right:?}"
    );

    // Radial gradient uses currentColor (green) at center (20, 30) and black at corners (1, 21).
    let center = image.pixel(20, 30).ok_or("center pixel")?;
    let corner = image.pixel(1, 21).ok_or("corner pixel")?;
    assert!(
        center[1] > 200 && center[3] == 255,
        "expected green center, got {center:?}"
    );
    assert!(
        corner[1] < 30 && corner[3] == 255,
        "expected dark corner, got {corner:?}"
    );
    Ok(())
}
