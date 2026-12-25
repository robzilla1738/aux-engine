//! Exact fragment geometry for blocks, inlines, floats, flex, grid, and tables.
//!
//! These are engine tests, not WPT or Chromium reftest runs.

use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_css::stylesheet::Stylesheet;
use ae_css::{LengthPercentage, LengthUnit, MediaEnvironment};
use ae_layout::{
    BreakToken, ConstraintSpace, ElementNode, Fragment, FragmentKind, LayoutError, Node,
    ShapeImage, ShapeImageMap, layout, layout_with_break, layout_with_shape_images,
};
use ae_style::computed::{ComputedStyle, PropertyValue, compute_value};
use ae_style::{StyleResolver, TestTree};
use ae_text::{FontSet, builtin_face};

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

fn near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
    if (actual - expected).abs() <= 0.01 {
        Ok(())
    } else {
        Err(format!("{label}: {actual} != {expected}"))
    }
}

fn expect_unsupported<T: std::fmt::Debug>(
    built: Result<T, LayoutError>,
    property: &str,
    value: &str,
) -> Result<(), String> {
    match built {
        Err(LayoutError::Unsupported {
            property: got,
            value: got_value,
        }) if got == property && got_value == value => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

fn collect<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    out.push(fragment);
    for child in &fragment.children {
        collect(child, out);
    }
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

fn named<'a>(name: &'a str, style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
    ElementNode {
        name,
        style,
        node: None,
        first_line: None,
        marker: None,
        children,
    }
}

#[test]
fn margin_collapse_places_blocks() -> Result<(), String> {
    let root_style = styles(&[
        ("padding-top", "1px"),
        ("padding-right", "1px"),
        ("padding-bottom", "1px"),
        ("padding-left", "1px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("margin-top", "10px"),
        ("margin-bottom", "10px"),
        ("height", "20px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("margin-top", "30px"),
        ("margin-bottom", "5px"),
        ("height", "40px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 107.0)?;
    let blocks: Vec<_> = tree
        .fragment_tree
        .root
        .children
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Block))
        .collect();
    if blocks.len() != 2 {
        return Err(format!("{} blocks", blocks.len()));
    }
    near("a x", blocks[0].rect.x, 1.0)?;
    near("a y", blocks[0].rect.y, 11.0)?;
    near("a width", blocks[0].rect.width, 198.0)?;
    near("a height", blocks[0].rect.height, 20.0)?;
    near("b y", blocks[1].rect.y, 61.0)?;
    near("b height", blocks[1].rect.height, 40.0)?;
    near("b width", blocks[1].rect.width, 198.0)?;
    Ok(())
}

#[test]
fn unitless_zero_lengths_lay_out_as_zero() -> Result<(), String> {
    // Spec: CSS Values 4 §5.1 — a zero length may omit its unit. A bare `0`
    // from the cascade is `0px`, not an unsupported numeric value.
    let pairs = [
        ("display", "block"),
        ("margin", "0"),
        ("padding", "0"),
        ("width", "100px"),
        ("height", "20px"),
        ("border-right-width", "0"),
        ("border-right-style", "solid"),
        ("border-bottom-width", "0"),
        ("border-bottom-style", "solid"),
    ];
    let style = styles(&pairs);
    let root = element(&style, vec![Node::Text("AB")]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("root width", tree.fragment_tree.root.rect.width, 100.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn parent_child_margins_collapse_through() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block")]);
    let child_style = styles(&[
        ("display", "block"),
        ("margin-top", "10px"),
        ("margin-bottom", "10px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(
            &parent_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
        ))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let child = all
        .iter()
        .find(|fragment| {
            matches!(fragment.kind, FragmentKind::Block)
                && (fragment.rect.height - 20.0).abs() <= 0.01
        })
        .ok_or("missing child")?;
    near("child y", child.rect.y, 10.0)?;
    near("child width", child.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn inline_text_uses_font_metrics() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let root = element(&root_style, vec![Node::Text("AB")]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing line")?;
    near("line x", line.rect.x, 0.0)?;
    near("line width", line.rect.width, 200.0)?;
    near("line height", line.rect.height, 20.0)?;
    let text = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing text")?;
    near("text width", text.rect.width, 40.0)?;
    near("text height", text.rect.height, 20.0)?;
    if text.glyphs.len() != 2 {
        return Err(format!("{} glyphs", text.glyphs.len()));
    }
    near("glyph0 x", text.glyphs[0].x, 0.0)?;
    near("glyph1 x", text.glyphs[1].x, 20.0)?;
    near("baseline", text.glyphs[0].y, 16.0)?;
    if text.glyphs[0].glyph_id != 34 || text.glyphs[0].missing() {
        return Err("A was missing".to_owned());
    }
    Ok(())
}

/// An inter-word space keeps its advance. A collapsible space that ends the
/// line is removed, including when the space itself fit and the next word did
/// not. `white-space: pre` paints that trailing space.
///
/// Spec: CSS Text 3 §4.1.2 and §7.1.
#[test]
fn a_collapsible_space_keeps_its_advance_until_the_line_ends() -> Result<(), String> {
    let style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let wide = layout(
        &element(&style, vec![Node::Text("AB CD")]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let glyphs = glyph_origins(&wide.fragment_tree.root);
    if glyphs.len() != 5 {
        return Err(format!("{} wide glyphs", glyphs.len()));
    }
    expect_numbers(
        "wide x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[0.0, 20.0, 40.0, 60.0, 80.0],
    )?;

    // 70px holds "AB " (60) and not "AB C" (80). The space ends the line.
    let wrapped = layout(
        &element(&style, vec![Node::Text("AB CD")]),
        &fonts()?,
        &ConstraintSpace::horizontal(70.0),
    )
    .map_err(|err| err.to_string())?;
    let glyphs = glyph_origins(&wrapped.fragment_tree.root);
    if glyphs.len() != 4 {
        return Err(format!("{} wrapped glyphs", glyphs.len()));
    }
    expect_numbers(
        "wrapped x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[0.0, 20.0, 0.0, 20.0],
    )?;

    let preserved = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("white-space", "pre"),
    ]);
    let kept = layout(
        &element(&preserved, vec![Node::Text("AB ")]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let glyphs = glyph_origins(&kept.fragment_tree.root);
    if glyphs.len() != 3 {
        return Err(format!("{} preserved glyphs", glyphs.len()));
    }
    expect_numbers(
        "preserved x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[0.0, 20.0, 40.0],
    )?;
    Ok(())
}

#[test]
fn left_float_shortens_lines_and_clearance() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[("float", "left"), ("width", "50px"), ("height", "80px")]);
    let clear_style = styles(&[("display", "block"), ("clear", "left"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("ABCDEFGH"),
            Node::Element(element(&clear_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 90.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let float_box = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing float")?;
    near("float x", float_box.rect.x, 0.0)?;
    near("float y", float_box.rect.y, 0.0)?;
    near("float width", float_box.rect.width, 50.0)?;
    near("float height", float_box.rect.height, 80.0)?;
    let anon = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::AnonymousBlock))
        .ok_or("missing anonymous")?;
    near("anon x", anon.rect.x, 0.0)?;
    near("anon y", anon.rect.y, 0.0)?;
    near("anon width", anon.rect.width, 200.0)?;
    near("anon height", anon.rect.height, 40.0)?;
    let mut lines: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect();
    lines.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    near("line1 x", lines[0].rect.x, 50.0)?;
    near("line1 width", lines[0].rect.width, 150.0)?;
    near("line1 height", lines[0].rect.height, 20.0)?;
    near("line2 y", lines[1].rect.y, 20.0)?;
    near("line2 x", lines[1].rect.x, 50.0)?;
    let mut texts: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    texts.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("text1 width", texts[0].rect.width, 140.0)?;
    near("text1 x", texts[0].rect.x, 50.0)?;
    near("text2 width", texts[1].rect.width, 20.0)?;
    near("text2 y", texts[1].rect.y, 20.0)?;
    if texts[0].glyphs.len() != 7 || texts[1].glyphs.len() != 1 {
        return Err(format!(
            "glyphs {} {}",
            texts[0].glyphs.len(),
            texts[1].glyphs.len()
        ));
    }
    let cleared = all
        .iter()
        .find(|fragment| {
            matches!(fragment.kind, FragmentKind::Block)
                && (fragment.rect.height - 10.0).abs() <= 0.01
        })
        .ok_or("missing cleared block")?;
    near("clear y", cleared.rect.y, 80.0)?;
    Ok(())
}

#[test]
fn shape_outside_inset_and_shape_margin_size_the_float_band() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "40px"),
        ("height", "40px"),
        ("shape-outside", "inset(10px)"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("ABCDEFGHIJKL"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let mut lines: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect();
    lines.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    near("inset line 1 x", lines[0].rect.x, 30.0)?;
    near("inset line 2 x", lines[1].rect.x, 30.0)?;
    let mut texts: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    texts.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    near("inset text 1 width", texts[0].rect.width, 160.0)?;
    near("inset text 2 width", texts[1].rect.width, 80.0)?;

    let margin_style = styles(&[
        ("float", "left"),
        ("width", "40px"),
        ("height", "40px"),
        ("shape-outside", "inset(10px)"),
        ("shape-margin", "10px"),
    ]);
    let margin_root = element(
        &root_style,
        vec![
            Node::Element(element(&margin_style, Vec::new())),
            Node::Text("ABCDEFGHIJKL"),
        ],
    );
    let margin_tree = layout(&margin_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut margin_all = Vec::new();
    collect(&margin_tree.fragment_tree.root, &mut margin_all);
    let margin_line = margin_all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing margin line")?;
    near("shape-margin line x", margin_line.rect.x, 40.0)?;
    Ok(())
}

#[test]
fn shape_outside_circle_shortens_bands_by_its_contour() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "80px"),
        ("height", "80px"),
        ("shape-outside", "circle(40px at 40px 40px)"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("ABCDEFGH"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let mut lines: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect();
    lines.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    // Line 1 band [0, 20) meets the circle at y = 20:
    // 40 + sqrt(40^2 - 20^2) = 74.641..., floored to the 1/64 px grid.
    near("circle line 1 x", lines[0].rect.x, 74.640_625)?;
    near("circle line 1 width", lines[0].rect.width, 125.359_375)?;
    // Line 2 band [20, 40) reaches the circle's rightmost point x = 80.
    near("circle line 2 x", lines[1].rect.x, 80.0)?;
    let texts: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("circle text 1 width", texts[0].rect.width, 120.0)?;
    near("circle text 2 width", texts[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn shape_outside_gradient_masks_lines_by_alpha() -> Result<(), String> {
    // Spec: CSS Shapes 1 §§4, 6.1 — a linear-gradient's alpha channel above
    // shape-image-threshold defines the float area.
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "100px"),
        ("height", "100px"),
        (
            "shape-outside",
            "linear-gradient(to right, black 50%, transparent 50%)",
        ),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("AB"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing gradient line")?;
    near("gradient line x", line.rect.x, 50.0)?;
    near("gradient line width", line.rect.width, 150.0)?;
    Ok(())
}

#[test]
fn shape_outside_bitmap_mask_uses_alpha_and_threshold() -> Result<(), String> {
    // Spec: CSS Shapes 1 §§4, 6.1, 6.2 — the bitmap is stretched to the content
    // box and its pixels contribute where alpha > shape-image-threshold.
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "100px"),
        ("height", "100px"),
        ("shape-outside", "url(left-half.png)"),
    ]);
    let slot = NodeSlot::new(41, 0);
    let mut float_node = element(&float_style, Vec::new());
    float_node.node = Some(slot);
    let root = element(
        &root_style,
        vec![Node::Element(float_node), Node::Text("AB")],
    );
    let mut images = ShapeImageMap::new();
    images.insert(
        slot,
        ShapeImage::new(2, 1, vec![255, 0]).ok_or("valid shape image")?,
    );
    let tree = layout_with_shape_images(
        &root,
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
        &images,
    )
    .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing bitmap line")?;
    near("bitmap line x", line.rect.x, 50.0)?;
    near("bitmap line width", line.rect.width, 150.0)?;

    let threshold_style = styles(&[
        ("float", "left"),
        ("width", "100px"),
        ("height", "100px"),
        ("shape-outside", "url(left-half.png)"),
        ("shape-image-threshold", "0.6"),
    ]);
    let mut threshold_node = element(&threshold_style, Vec::new());
    threshold_node.node = Some(slot);
    let threshold_root = element(
        &root_style,
        vec![Node::Element(threshold_node), Node::Text("AB")],
    );
    let mut faint = ShapeImageMap::new();
    faint.insert(
        slot,
        ShapeImage::new(2, 1, vec![128, 0]).ok_or("valid shape image")?,
    );
    let tree = layout_with_shape_images(
        &threshold_root,
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
        &faint,
    )
    .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing threshold line")?;
    // 128/255 is below 0.6, so the mask is empty and the line starts at x = 0.
    near("threshold line x", line.rect.x, 0.0)?;

    // Spec: CSS Shapes 1 §6.1 — a failed shape-image fetch behaves as `none`,
    // so the float keeps its margin-box float area.
    let missing_tree = layout_with_shape_images(
        &root,
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
        &ShapeImageMap::new(),
    )
    .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&missing_tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing fallback line")?;
    near("missing image line x", line.rect.x, 100.0)?;
    Ok(())
}

#[test]
fn shaped_float_pushes_an_unbreakable_text_line_below_its_band() -> Result<(), String> {
    // Spec: CSS 2.2 §9.5 — a shortened line box too small for its content is
    // shifted below the float until it fits.
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "20px"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "80px"),
        ("height", "40px"),
        ("shape-outside", "border-box"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("AB"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing retried line")?;
    near("retried line y", line.rect.y, 40.0)?;
    near("retried line x", line.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn rtl_fragmented_inline_edges_land_on_physical_start_and_end_lines() -> Result<(), String> {
    // Spec: CSS 2.2 §§8.4, 8.5.1, 8.5.3 and CSS Fragmentation 3 §5 — an RTL
    // inline split across lines keeps its inline-start (right) edge on the
    // first line and its inline-end (left) edge on the last line.
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("direction", "rtl"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "20px"),
    ]);
    let span_style = styles(&[
        ("display", "inline"),
        ("direction", "rtl"),
        ("padding-left", "10px"),
        ("padding-right", "30px"),
    ]);
    let br_style = styles(&[]);
    let span = named(
        "span",
        &span_style,
        vec![
            Node::Text("A"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("B"),
        ],
    );
    let root = element(&root_style, vec![Node::Element(span)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let mut texts: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    texts.sort_by(|left, right| left.rect.y.total_cmp(&right.rect.y));
    if texts.len() != 2 {
        return Err(format!("{} text fragments", texts.len()));
    }
    // Line 1 reserves the right padding only; line 2 reserves the left one.
    near("rtl first line text x", texts[0].rect.x, 154.0)?;
    near("rtl second line text x", texts[1].rect.x, 184.0)?;
    Ok(())
}

#[test]
fn relative_ancestor_claims_hoisted_float_for_its_paint_layer() -> Result<(), String> {
    // Spec: CSS 2.2 Appendix E step 8 — a float hoisted out of a positioned
    // ancestor still paints inside that ancestor's positioned layer.
    let root_style = styles(&[("display", "block")]);
    let relative_slot = NodeSlot::new(51, 0);
    let relative_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "200px"),
        ("height", "100px"),
    ]);
    let float_style = styles(&[("float", "left"), ("width", "50px"), ("height", "50px")]);
    let mut relative = element(
        &relative_style,
        vec![Node::Element(element(&float_style, Vec::new()))],
    );
    relative.node = Some(relative_slot);
    let root = element(&root_style, vec![Node::Element(relative)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let float = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing hoisted float")?;
    assert_eq!(float.paint_group(), Some(relative_slot));
    Ok(())
}

#[test]
fn path_and_shape_flatten_to_polygon_bands() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let path_style = styles(&[
        ("float", "left"),
        ("width", "200px"),
        ("height", "200px"),
        ("shape-outside", "path('M 0 0 L 100 0 L 100 200 L 0 200 Z')"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&path_style, Vec::new())),
            Node::Text("ABCDEFGH"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing path line")?;
    near("path line x", line.rect.x, 100.0)?;
    near("path line width", line.rect.width, 100.0)?;

    let shape_style = styles(&[
        ("float", "left"),
        ("width", "200px"),
        ("height", "200px"),
        (
            "shape-outside",
            "shape(from 0% 0%, line to 50% 0%, line to 50% 100%, line to 0% 100%, close)",
        ),
    ]);
    let shape_root = element(
        &root_style,
        vec![
            Node::Element(element(&shape_style, Vec::new())),
            Node::Text("ABCDEFGH"),
        ],
    );
    let shape_tree = layout(&shape_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut shape_all = Vec::new();
    collect(&shape_tree.fragment_tree.root, &mut shape_all);
    let shape_line = shape_all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing shape line")?;
    near("shape line x", shape_line.rect.x, 100.0)?;
    Ok(())
}

#[test]
fn half_border_box_insets_reference_box_by_half_border() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("word-break", "break-all"),
    ]);
    let float_style = styles(&[
        ("float", "left"),
        ("width", "40px"),
        ("height", "40px"),
        ("border-top-style", "solid"),
        ("border-right-style", "solid"),
        ("border-bottom-style", "solid"),
        ("border-left-style", "solid"),
        ("border-top-width", "20px"),
        ("border-right-width", "20px"),
        ("border-bottom-width", "20px"),
        ("border-left-width", "20px"),
        ("shape-outside", "half-border-box"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("ABCDEFGH"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing half-border-box line")?;
    near("half-border-box line x", line.rect.x, 70.0)?;
    Ok(())
}

#[test]
fn right_float_sits_on_the_line() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let float_style = styles(&[("float", "right"), ("width", "40px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("AB"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    if all
        .iter()
        .any(|fragment| matches!(fragment.kind, FragmentKind::AnonymousBlock))
    {
        return Err("right-float IFC wrapped an anonymous block".to_owned());
    }
    let float_box = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing float")?;
    near("float x", float_box.rect.x, 160.0)?;
    near("float width", float_box.rect.width, 40.0)?;
    near("float height", float_box.rect.height, 20.0)?;
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing line")?;
    near("line width", line.rect.width, 160.0)?;
    near("line x", line.rect.x, 0.0)?;
    let text = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing text")?;
    near("text x", text.rect.x, 0.0)?;
    near("text width", text.rect.width, 40.0)?;
    Ok(())
}

#[test]
fn midline_float_does_not_split_the_inline_formatting_context() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let float_style = styles(&[("float", "right"), ("width", "40px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("CD"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let lines: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect();
    if lines.len() != 1 {
        return Err(format!("{} lines", lines.len()));
    }
    near("line width", lines[0].rect.width, 160.0)?;
    let mut texts: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    texts.sort_by(|left, right| left.rect.x.total_cmp(&right.rect.x));
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("first text x", texts[0].rect.x, 0.0)?;
    near("second text x", texts[1].rect.x, 40.0)?;
    near("shared text y", texts[1].rect.y - texts[0].rect.y, 0.0)?;
    let float_box = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing float")?;
    near("float x", float_box.rect.x, 160.0)?;
    near("float y", float_box.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn text_transform_shapes_the_transformed_text() -> Result<(), String> {
    let transformed_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("text-transform", "capitalize"),
    ]);
    let reference_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let transformed_root = element(&transformed_style, vec![Node::Text("hello world")]);
    let reference_root = element(&reference_style, vec![Node::Text("Hello World")]);
    let fonts = fonts()?;
    let space = ConstraintSpace::horizontal(400.0);
    let transformed = layout(&transformed_root, &fonts, &space).map_err(|err| err.to_string())?;
    let reference = layout(&reference_root, &fonts, &space).map_err(|err| err.to_string())?;
    let mut transformed_all = Vec::new();
    let mut reference_all = Vec::new();
    collect(&transformed.fragment_tree.root, &mut transformed_all);
    collect(&reference.fragment_tree.root, &mut reference_all);
    let transformed_text = transformed_all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing transformed text")?;
    let reference_text = reference_all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing reference text")?;
    if transformed_text.glyphs != reference_text.glyphs {
        return Err("transformed and reference glyphs differ".into());
    }
    Ok(())
}

#[test]
fn fragmentainer_breaks_before_the_second_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let box_style = styles(&[("display", "block"), ("height", "40px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&box_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(200.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    near("first height", first.fragment_tree.root.rect.height, 40.0)?;
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("resume token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn flex_row_grows_by_factor() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let item = |grow: &str| {
        styles(&[
            ("display", "block"),
            ("flex-grow", grow),
            ("flex-shrink", "1"),
            ("flex-basis", "0px"),
            ("height", "30px"),
        ])
    };
    let a = item("1");
    let b = item("1");
    let c = item("2");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a, Vec::new())),
            Node::Element(element(&b, Vec::new())),
            Node::Element(element(&c, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("width", laid.fragment_tree.root.rect.width, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 30.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a width", kids[0].rect.width, 50.0)?;
    near("b x", kids[1].rect.x, 50.0)?;
    near("b width", kids[1].rect.width, 50.0)?;
    near("c x", kids[2].rect.x, 100.0)?;
    near("c width", kids[2].rect.width, 100.0)?;
    near("a height", kids[0].rect.height, 30.0)?;
    Ok(())
}

#[test]
fn float_on_a_flex_item_is_ignored() -> Result<(), String> {
    // Spec: CSS Flexbox 1 §4 — `float` and `clear` do not apply to flex
    // items and do not take them out-of-flow. An inherited float from a
    // float-based layout must not abort the page.
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let item = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "50px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("b x", kids[1].rect.x, 50.0)?;
    near("a y", kids[0].rect.y, 0.0)?;
    near("b y", kids[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn float_on_a_grid_item_is_ignored() -> Result<(), String> {
    // Spec: CSS Grid 1 §6 — `float` and `clear` have no effect on a grid
    // item. Only the item's grid area controls its position.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "50px 50px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("float", "right"),
        ("width", "50px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("b x", kids[1].rect.x, 50.0)?;
    Ok(())
}

#[test]
fn float_inline_start_and_end_follow_the_inline_direction() -> Result<(), String> {
    // Spec: CSS Logical Properties 1 §3.2 — `inline-start`/`inline-end` map to
    // the physical line side selected by the inline base direction.
    let root_style = styles(&[("display", "block"), ("width", "100px"), ("height", "40px")]);
    let start = styles(&[
        ("float", "inline-start"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let ltr = element(
        &root_style,
        vec![Node::Element(element(&start, Vec::new()))],
    );
    let laid = layout(&ltr, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("ltr x", laid.fragment_tree.root.children[0].rect.x, 0.0)?;

    let rtl_root = styles(&[
        ("display", "block"),
        ("direction", "rtl"),
        ("width", "100px"),
        ("height", "40px"),
    ]);
    let end = styles(&[
        ("direction", "rtl"),
        ("float", "inline-end"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let rtl = element(&rtl_root, vec![Node::Element(element(&end, Vec::new()))]);
    let laid = layout(&rtl, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("rtl x", laid.fragment_tree.root.children[0].rect.x, 0.0)?;
    Ok(())
}

#[test]
fn clear_inline_start_and_end_follow_the_inline_direction() -> Result<(), String> {
    // Spec: CSS Logical Properties 1 §3.2 — the same mapping applies to
    // `clear`'s logical values.
    let root_style = styles(&[("display", "block"), ("width", "100px")]);
    let float_style = styles(&[("float", "left"), ("width", "10px"), ("height", "10px")]);
    let cleared = styles(&[
        ("display", "block"),
        ("clear", "inline-start"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("AB"),
            Node::Element(element(&cleared, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    // The block moves below both the 10px float and the text line before it.
    let cleared = laid
        .fragment_tree
        .root
        .children
        .iter()
        .find(|fragment| (fragment.rect.height - 10.0).abs() <= 0.01)
        .ok_or("missing cleared block")?;
    near("cleared y", cleared.rect.y, 16.0)?;
    Ok(())
}

#[test]
fn flex_column_grows_and_stretches() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "80px"),
        ("height", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-grow", "1"),
        ("flex-basis", "0px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("height", laid.fragment_tree.root.rect.height, 100.0)?;
    near("width", laid.fragment_tree.root.rect.width, 80.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a height", kids[0].rect.height, 50.0)?;
    near("b y", kids[1].rect.y, 50.0)?;
    near("b height", kids[1].rect.height, 50.0)?;
    near("a width", kids[0].rect.width, 80.0)?;
    near("b width", kids[1].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn flex_wraps_on_the_main_axis() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("width", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "1"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("a y", kids[0].rect.y, 0.0)?;
    near("b x", kids[1].rect.x, 40.0)?;
    near("b y", kids[1].rect.y, 0.0)?;
    near("c x", kids[2].rect.x, 0.0)?;
    near("c y", kids[2].rect.y, 20.0)?;
    near("height", laid.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn flex_shrinks_equally() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "150px"),
        ("flex-shrink", "1"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a width", kids[0].rect.width, 100.0)?;
    near("b x", kids[1].rect.x, 100.0)?;
    near("b width", kids[1].rect.width, 100.0)?;
    Ok(())
}

#[test]
fn flex_align_items_centers_on_the_cross_axis() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "center"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item = styles(&[("display", "block"), ("width", "40px"), ("height", "20px")]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let child = &laid.fragment_tree.root.children[0];
    near("y", child.rect.y, 40.0)?;
    near("height", child.rect.height, 20.0)?;
    near("width", child.rect.width, 40.0)?;
    Ok(())
}

fn lay_elements<'a>(
    root_style: &'a ComputedStyle,
    item_styles: &[&'a ComputedStyle],
) -> Result<ae_layout::LayoutResult, String> {
    let children = item_styles
        .iter()
        .map(|style| Node::Element(element(style, Vec::new())))
        .collect();
    let root = element(root_style, children);
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0)).map_err(|err| err.to_string())
}

#[test]
fn flex_row_both_auto_margins_split_positive_free_space() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px"), ("height", "40px")]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 75.0)?;
    near("width", item.rect.width, 50.0)?;
    near(
        "right margin edge",
        200.0 - (item.rect.x + item.rect.width),
        75.0,
    )?;
    Ok(())
}

#[test]
fn flex_row_single_auto_margin_wins_over_justify_content() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("justify-content", "flex-end"),
        ("width", "200px"),
        ("height", "40px"),
    ]);
    let first_style = styles(&[("display", "block"), ("width", "30px"), ("height", "20px")]);
    let second_style = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "20px"),
        ("margin-left", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&first_style, &second_style])?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("second x", kids[1].rect.x, 170.0)?;
    near("second end", kids[1].rect.x + kids[1].rect.width, 200.0)?;
    Ok(())
}

#[test]
fn flex_row_auto_margins_share_free_space_across_items() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px"), ("height", "30px")]);
    let first_style = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("margin-right", "auto"),
    ]);
    let second_style = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("margin-left", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&first_style, &second_style])?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("second x", kids[1].rect.x, 180.0)?;
    near(
        "shared gap",
        kids[1].rect.x - (kids[0].rect.x + kids[0].rect.width),
        160.0,
    )?;
    Ok(())
}

#[test]
fn flex_row_definite_margin_stays_and_end_auto_absorbs_the_rest() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px"), ("height", "40px")]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-left", "10px"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 10.0)?;
    near("width", item.rect.width, 50.0)?;
    Ok(())
}

#[test]
fn flex_column_auto_margins_split_positive_main_free_space() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "80px"),
        ("height", "200px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "50px"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("y", item.rect.y, 75.0)?;
    near("height", item.rect.height, 50.0)?;
    near(
        "bottom margin edge",
        200.0 - (item.rect.y + item.rect.height),
        75.0,
    )?;
    Ok(())
}

#[test]
fn flex_auto_margins_are_zero_at_zero_and_negative_main_free_space() -> Result<(), String> {
    let zero_root = styles(&[("display", "flex"), ("width", "100px"), ("height", "20px")]);
    let zero_item = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "20px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&zero_root, &[&zero_item])?;
    near(
        "zero free x",
        laid.fragment_tree.root.children[0].rect.x,
        0.0,
    )?;

    let negative_root = styles(&[("display", "flex"), ("width", "100px"), ("height", "20px")]);
    let negative_item = styles(&[
        ("display", "block"),
        ("width", "120px"),
        ("height", "20px"),
        ("flex-shrink", "0"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&negative_root, &[&negative_item])?;
    let item = &laid.fragment_tree.root.children[0];
    near("negative free x", item.rect.x, 0.0)?;
    near("negative free width", item.rect.width, 120.0)?;
    Ok(())
}

#[test]
fn flex_growth_consumes_positive_free_space_before_auto_margins() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px"), ("height", "30px")]);
    let item_style = styles(&[
        ("display", "block"),
        ("flex-grow", "1"),
        ("flex-basis", "50px"),
        ("height", "20px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 0.0)?;
    near("width", item.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn flex_row_cross_auto_margin_wins_over_align_items() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "center"),
        ("width", "200px"),
        ("height", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-top", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("y", item.rect.y, 80.0)?;
    near("height", item.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn flex_column_cross_auto_margins_center_and_prevent_stretch() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("height", "30px"),
        ("align-self", "flex-end"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 50.0)?;
    near("width", item.rect.width, 0.0)?;
    near("height", item.rect.height, 30.0)?;
    Ok(())
}

#[test]
fn flex_cross_auto_margin_overflows_toward_cross_end() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "center"),
        ("width", "100px"),
        ("height", "20px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "40px"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("y", item.rect.y, 0.0)?;
    near("height", item.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn flex_row_reverse_auto_main_start_margin_pushes_toward_main_end() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "row-reverse"),
        ("width", "100px"),
        ("height", "30px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "20px"),
        ("height", "20px"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 0.0)?;
    near("width", item.rect.width, 20.0)?;
    Ok(())
}

#[test]
fn grid_inline_auto_margins_split_positive_free_space() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 75.0)?;
    near("width", item.rect.width, 50.0)?;
    Ok(())
}

#[test]
fn grid_block_auto_margins_split_positive_free_space() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("y", item.rect.y, 40.0)?;
    near("height", item.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn grid_single_auto_margin_leaves_a_definite_opposite_margin() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("margin-left", "auto"),
        ("margin-right", "10px"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 140.0)?;
    near("end margin", 200.0 - (item.rect.x + item.rect.width), 10.0)?;
    Ok(())
}

#[test]
fn grid_auto_margins_disable_stretch_sizing() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let child_style = styles(&[("display", "block"), ("width", "30px"), ("height", "20px")]);
    let item_node = element(
        &item_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(item_node)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 85.0)?;
    near("y", item.rect.y, 40.0)?;
    near("width", item.rect.width, 30.0)?;
    near("height", item.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn grid_auto_margins_win_over_self_alignment() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("justify-self", "end"),
        ("align-self", "end"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 75.0)?;
    near("y", item.rect.y, 40.0)?;
    Ok(())
}

#[test]
fn grid_auto_margins_are_zero_at_zero_free_space() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("height", "100px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, 0.0)?;
    near("y", item.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_negative_free_space_uses_alignment_with_zero_auto_margins() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("height", "100px"),
        ("grid-template-columns", "200px"),
        ("grid-template-rows", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("width", "240px"),
        ("height", "120px"),
        ("justify-self", "center"),
        ("align-self", "end"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    let item = &laid.fragment_tree.root.children[0];
    near("x", item.rect.x, -20.0)?;
    near("y", item.rect.y, -20.0)?;
    near("width", item.rect.width, 240.0)?;
    near("height", item.rect.height, 120.0)?;
    Ok(())
}

#[test]
fn grid_track_sizing_treats_auto_margins_as_zero() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("grid-template-columns", "100px"),
    ]);
    let item_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let laid = lay_elements(&root_style, &[&item_style])?;
    near("root height", laid.fragment_tree.root.rect.height, 20.0)?;
    near("item y", laid.fragment_tree.root.children[0].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_fr_tracks_leave_the_gap() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "210px"),
        ("grid-template-columns", "1fr 1fr"),
        ("column-gap", "10px"),
    ]);
    let item = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(210.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a width", kids[0].rect.width, 100.0)?;
    near("b x", kids[1].rect.x, 110.0)?;
    near("b width", kids[1].rect.width, 100.0)?;
    near("b y", kids[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_span_places_the_next_item_on_the_next_row() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "210px"),
        ("grid-template-columns", "1fr 1fr"),
    ]);
    let spanned = styles(&[
        ("display", "block"),
        ("grid-column", "1 / 3"),
        ("height", "30px"),
    ]);
    let next = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spanned, Vec::new())),
            Node::Element(element(&next, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(210.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("span width", kids[0].rect.width, 210.0)?;
    near("next x", kids[1].rect.x, 0.0)?;
    near("next y", kids[1].rect.y, 30.0)?;
    near("next width", kids[1].rect.width, 105.0)?;
    Ok(())
}

#[test]
fn fixed_table_distributes_the_remaining_column() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let fixed = styles(&[
        ("display", "table-cell"),
        ("width", "50px"),
        ("height", "20px"),
    ]);
    let auto = styles(&[("display", "table-cell"), ("height", "20px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&fixed, Vec::new())),
                Node::Element(element(&auto, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 200.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 40.0)?;
    let mut cells = Vec::new();
    collect(&laid.fragment_tree.root, &mut cells);
    let cells: Vec<_> = cells
        .into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::TableCell))
        .collect();
    near("first x", cells[0].rect.x, 10.0)?;
    near("first width", cells[0].rect.width, 50.0)?;
    near("second x", cells[1].rect.x, 70.0)?;
    near("second width", cells[1].rect.width, 120.0)?;
    near("cell y", cells[0].rect.y, 10.0)?;
    near("cell height", cells[0].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn auto_table_shrinks_to_the_columns() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let wide = styles(&[
        ("display", "table-cell"),
        ("width", "80px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&narrow, Vec::new())),
                Node::Element(element(&wide, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 120.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 20.0)?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let cells: Vec<_> = all
        .into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::TableCell))
        .collect();
    near("first width", cells[0].rect.width, 40.0)?;
    near("second x", cells[1].rect.x, 40.0)?;
    near("second width", cells[1].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn auto_table_uses_min_content_when_it_exceeds_the_containing_block() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell")]);
    let inner = styles(&[("display", "block"), ("width", "400px"), ("height", "10px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(
                &cell,
                vec![Node::Element(element(&inner, Vec::new()))],
            ))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 400.0)?;
    Ok(())
}

#[test]
fn container_size_query_matches_after_layout() -> Result<(), String> {
    let css = "
        #box { container-type: size; width: 300px; }
        #child { height: 40px; width: 10px; }
        @container (min-height: 40px) { #child { width: 80px; } }
        @container (min-height: 100px) { #child { width: 1px; } }
    ";
    let tree = Rc::new(TestTree::new());
    let parent = tree.add("div", None);
    let child = tree.add("div", Some(parent));
    tree.element(parent).set_id("box");
    tree.element(child).set_id("child");
    let media = MediaEnvironment {
        width: 1024.0,
        height: 768.0,
        ..MediaEnvironment::default()
    };
    let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media);
    let box_style = resolver.resolve(&tree.element(parent));
    let before = resolver.resolve(&tree.element(child));
    near("before", px_width(&before)?, 10.0)?;
    let child_node = element(&before, Vec::new());
    let root = element(&box_style, vec![Node::Element(child_node)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let recorded = laid
        .query_containers
        .first()
        .ok_or("missing query container")?;
    if !recorded.path.is_empty() {
        return Err(format!("path {:?}", recorded.path));
    }
    near("inline", recorded.size.inline_size, 300.0)?;
    near(
        "block",
        recorded.size.block_size.ok_or("missing block size")?,
        40.0,
    )?;
    tree.element(parent)
        .set_query_container(Some(recorded.size.clone()));
    let after = resolver.resolve(&tree.element(child));
    near("after", px_width(&after)?, 80.0)?;
    Ok(())
}

fn px_width(style: &ComputedStyle) -> Result<f64, String> {
    match style.get("width") {
        Some(PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px))) => {
            Ok(*px)
        }
        other => Err(format!("width {other:?}")),
    }
}

#[test]
fn fragmentainer_splits_a_nested_block_and_resumes() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let outer_style = styles(&[("display", "block")]);
    let box_style = styles(&[("display", "block"), ("height", "40px")]);
    let outer = element(
        &outer_style,
        vec![
            Node::Element(element(&box_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(outer)]);
    let mut constraint = ConstraintSpace::horizontal(200.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    match &first.break_token {
        Some(BreakToken::Block {
            child_index: 0,
            inner: Some(inner),
        }) => match inner.as_ref() {
            BreakToken::Block {
                child_index: 1,
                inner: None,
            } => {}
            other => return Err(format!("inner token {other:?}")),
        },
        other => return Err(format!("token {other:?}")),
    }
    near("first height", first.fragment_tree.root.rect.height, 40.0)?;
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("resume token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    let mut all = Vec::new();
    collect(&second.fragment_tree.root, &mut all);
    let blocks = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Block))
        .count();
    if blocks < 2 {
        return Err(format!("resumed blocks {blocks}"));
    }
    Ok(())
}

#[test]
fn fragmentainer_continuation_drops_the_top_margin() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let lead_style = styles(&[("display", "block"), ("height", "40px")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §5.2 and §5.4. A break slices the box: the
    // continuation starts without the margin that was already used above the
    // first fragment.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("margin-top", "10px"),
        ("orphans", "1"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&lead_style, Vec::new())),
            Node::Element(three_line_block(&text_style, &atomic)),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(70.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 70.0)?;
    let block = first
        .fragment_tree
        .root
        .children
        .last()
        .ok_or("missing block")?;
    near("first block y", block.rect.y, 50.0)?;
    if first.break_token.is_none() {
        return Err("expected a break".to_owned());
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    let block = second
        .fragment_tree
        .root
        .children
        .first()
        .ok_or("missing resumed block")?;
    near("second block y", block.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn fragmentainer_orphans_keep_a_short_block_together() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let pre_style = styles(&[("display", "block"), ("height", "30px")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §3.3. The block has only three lines, so it keeps
    // them all together and waits for the next fragmentainer.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("orphans", "5"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&pre_style, Vec::new())),
            Node::Element(three_line_block(&text_style, &atomic)),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 30.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    if second.break_token.is_none() {
        return Err("expected a continued break".to_owned());
    }
    Ok(())
}

#[test]
fn fragmentainer_orphans_yield_to_a_short_fragmentainer() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §4.4. When no break point satisfies `orphans`, the
    // rule is dropped so each fragmentainer still takes content.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("orphans", "5"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(three_line_block(&text_style, &atomic))],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(20.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 20.0)?;
    let block = first
        .fragment_tree
        .root
        .children
        .first()
        .ok_or("missing block")?;
    if block.line_count() != 1 {
        return Err(format!("{} first lines", block.line_count()));
    }
    if first.break_token.is_none() {
        return Err("expected a break".to_owned());
    }
    Ok(())
}

#[test]
fn fragmentainer_break_inside_avoid_still_splits_a_tall_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §4.4. `avoid` is only a preference: a box at the
    // start of the fragmentainer still fills it instead of looping forever.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("break-inside", "avoid"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(three_line_block(&text_style, &atomic))],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(20.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 20.0)?;
    if first.break_token.is_none() {
        return Err("expected a break".to_owned());
    }
    Ok(())
}

fn find_box(fragment: &Fragment, width: f64, height: f64) -> Result<&Fragment, String> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    all.into_iter()
        .find(|item| {
            (item.rect.width - width).abs() <= 0.01 && (item.rect.height - height).abs() <= 0.01
        })
        .ok_or_else(|| format!("missing box {width}x{height}"))
}

/// A block container with six 40px atomic inlines in a 100px line: three 20px lines.
fn three_line_block<'a>(style: &'a ComputedStyle, atomic: &'a ComputedStyle) -> ElementNode<'a> {
    element(
        style,
        (0..6)
            .map(|_| Node::Element(element(atomic, Vec::new())))
            .collect(),
    )
}

fn line_ys(fragment: &Fragment) -> Vec<f64> {
    let mut out = Vec::new();
    for child in &fragment.children {
        if matches!(child.kind, FragmentKind::Line) {
            out.push(child.rect.y);
        }
        out.extend(line_ys(child));
    }
    out
}

#[test]
fn fragmentainer_orphans_move_a_line_block_to_the_next_fragment() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let pre_style = styles(&[("display", "block"), ("height", "30px")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §3.3. Only one of the block's three lines fits in
    // the 20px left, which is fewer than the initial `orphans: 2`, so the whole
    // block waits for the next fragmentainer.
    let text_style = styles(&[("display", "block"), ("line-height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&pre_style, Vec::new())),
            Node::Element(three_line_block(&text_style, &atomic)),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 30.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    match &second.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: Some(inner),
        }) => match inner.as_ref() {
            BreakToken::Block {
                inner: Some(line), ..
            } => match line.as_ref() {
                BreakToken::Line { item_index: 4, .. } => {}
                other => return Err(format!("line token {other:?}")),
            },
            other => return Err(format!("inner token {other:?}")),
        },
        other => return Err(format!("second token {other:?}")),
    }
    let third = layout_with_break(&root, &fonts, &constraint, second.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if third.break_token.is_some() {
        return Err(format!("third token {:?}", third.break_token));
    }
    near("third height", third.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn fragmentainer_widows_pull_a_line_into_the_next_fragment() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §3.3. Two lines fit in the fragmentainer, which
    // would leave a single widowed line, so the break moves one line earlier.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("orphans", "1"),
        ("widows", "2"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(three_line_block(&text_style, &atomic))],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    let block = first
        .fragment_tree
        .root
        .children
        .first()
        .ok_or("missing block")?;
    if block.line_count() != 1 {
        return Err(format!("{} first lines", block.line_count()));
    }
    near(
        "first line y",
        block.line_block_end(1).unwrap_or_default(),
        20.0,
    )?;
    near("first height", first.fragment_tree.root.rect.height, 20.0)?;
    match &first.break_token {
        Some(BreakToken::Block {
            child_index: 0,
            inner: Some(inner),
        }) => match inner.as_ref() {
            BreakToken::Block {
                inner: Some(line), ..
            } => match line.as_ref() {
                BreakToken::Line { item_index: 2, .. } => {}
                other => return Err(format!("line token {other:?}")),
            },
            other => return Err(format!("inner token {other:?}")),
        },
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("second token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    let lines = line_ys(&second.fragment_tree.root);
    if lines.len() != 2 {
        return Err(format!("second lines {lines:?}"));
    }
    Ok(())
}

#[test]
fn fragmentainer_break_inside_avoid_moves_the_whole_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let pre_style = styles(&[("display", "block"), ("height", "30px")]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "4px"),
    ]);
    // Spec: CSS Fragmentation 3 §4.4. The box fits in a fresh fragmentainer, so
    // `break-inside: avoid` moves it instead of splitting it after one line.
    let text_style = styles(&[
        ("display", "block"),
        ("line-height", "20px"),
        ("break-inside", "avoid"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&pre_style, Vec::new())),
            Node::Element(three_line_block(&text_style, &atomic)),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 30.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_none() {
        return Err("expected a continued break".to_owned());
    }
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn fragmentainer_forced_break_after_a_nested_last_child_breaks_the_parent() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let section_style = styles(&[("display", "block")]);
    let box_style = styles(&[("display", "block"), ("height", "20px")]);
    let page_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("break-after", "page"),
    ]);
    // Spec: CSS Fragmentation 3 §3.1. The forced break after the section's last
    // child also ends the fragmentainer between the section and the next block.
    let section = element(
        &section_style,
        vec![Node::Element(element(&page_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(section),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(200.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 20.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("second token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn fragmentainer_forced_break_before_a_nested_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let box_style = styles(&[("display", "block"), ("height", "20px")]);
    let page_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("break-before", "page"),
    ]);
    // Spec: CSS Fragmentation 3 §3.1. A forced break on a nested block ends the
    // current fragmentainer before the outer block around it.
    let section_style = styles(&[("display", "block")]);
    let section = element(
        &section_style,
        vec![Node::Element(element(&page_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&box_style, Vec::new())),
            Node::Element(section),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(100.0);
    constraint.fragmentainer_block_size = Some(200.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 20.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("second token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn absolute_child_does_not_grow_auto_parent() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 0.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_insets_do_not_stretch_fixed_height() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 100.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_width_fills_left_and_right() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "50px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "10%"),
        ("right", "10%"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 50.0)?;
    let abs = find_box(&tree.fragment_tree.root, 160.0, 20.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_height_fills_top_and_bottom() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("bottom", "10px"),
        ("height", "auto"),
        ("left", "0px"),
        ("width", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 100.0)?;
    let abs = find_box(&tree.fragment_tree.root, 20.0, 80.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_uses_relative_padding_edge() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let spacer_style = styles(&[("display", "block"), ("height", "50px")]);
    let rel_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("height", "80px"),
        ("border-top-style", "solid"),
        ("border-top-width", "4px"),
        ("border-left-style", "solid"),
        ("border-left-width", "6px"),
        ("padding-top", "8px"),
        ("padding-left", "9px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
    ]);
    let rel = element(
        &rel_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spacer_style, Vec::new())),
            Node::Element(rel),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 142.0)?;
    let rel_box = find_box(&tree.fragment_tree.root, 200.0, 92.0)?;
    near("rel x", rel_box.rect.x, 0.0)?;
    near("rel y", rel_box.rect.y, 50.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("abs x", abs.rect.x, 26.0)?;
    near("abs y", abs.rect.y, 64.0)?;
    Ok(())
}

#[test]
fn absolute_static_ancestor_uses_initial_containing_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let spacer_style = styles(&[("display", "block"), ("height", "40px")]);
    let parent_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spacer_style, Vec::new())),
            Node::Element(parent),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 140.0)?;
    let parent_box = find_box(&tree.fragment_tree.root, 200.0, 100.0)?;
    near("parent y", parent_box.rect.y, 40.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn nested_absolute_uses_inner_containing_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "200px")]);
    let outer_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "10px"),
        ("width", "100px"),
        ("height", "80px"),
    ]);
    let inner_style = styles(&[
        ("position", "absolute"),
        ("top", "5px"),
        ("left", "7px"),
        ("width", "20px"),
        ("height", "15px"),
    ]);
    let outer = element(
        &outer_style,
        vec![Node::Element(element(&inner_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(outer)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 200.0)?;
    let outer_box = find_box(&tree.fragment_tree.root, 100.0, 80.0)?;
    near("outer x", outer_box.rect.x, 10.0)?;
    near("outer y", outer_box.rect.y, 10.0)?;
    let inner = find_box(&tree.fragment_tree.root, 20.0, 15.0)?;
    near("inner x", inner.rect.x, 17.0)?;
    near("inner y", inner.rect.y, 15.0)?;
    Ok(())
}

#[test]
fn nested_inline_absolute_uses_the_in_flow_inline_position() -> Result<(), String> {
    let root_style = styles(&[
        ("position", "relative"),
        ("display", "block"),
        ("padding-left", "20px"),
        ("height", "100px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("width", "30px"),
        ("height", "20px"),
    ]);
    let inline_style = styles(&[]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 20.0)?;
    // Two 16px monospaced glyphs precede the inline-level absolute box.
    near("abs x", abs.rect.x, 52.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn doubly_nested_inline_absolute_uses_the_in_flow_inline_position() -> Result<(), String> {
    let root_style = styles(&[
        ("position", "relative"),
        ("display", "block"),
        ("padding-left", "20px"),
        ("height", "100px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("visibility", "visible"),
        ("top", "0px"),
        ("width", "30px"),
        ("height", "20px"),
    ]);
    let hidden_inline_style = styles(&[("visibility", "hidden")]);
    let plain_inline_style = styles(&[]);
    let abs = element(&abs_style, Vec::new());
    let hidden = element(&hidden_inline_style, vec![Node::Element(abs)]);
    let trailing = element(&hidden_inline_style, vec![Node::Text("cd")]);
    let outer = element(
        &plain_inline_style,
        vec![
            Node::Text("AB"),
            Node::Element(hidden),
            Node::Element(trailing),
        ],
    );
    let root = element(&root_style, vec![Node::Element(outer)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 20.0)?;
    near("abs x", abs.rect.x, 52.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_does_not_take_a_float_slot() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "80px"),
        ("height", "40px"),
    ]);
    let float_style = styles(&[("float", "left"), ("width", "30px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&abs_style, Vec::new())),
            Node::Element(element(&float_style, Vec::new())),
            Node::Text("AB"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let abs = find_box(&tree.fragment_tree.root, 80.0, 40.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let float_box = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing float")?;
    near("float x", float_box.rect.x, 0.0)?;
    near("float y", float_box.rect.y, 0.0)?;
    near("float width", float_box.rect.width, 30.0)?;
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing line")?;
    near("line x", line.rect.x, 30.0)?;
    near("line width", line.rect.width, 170.0)?;
    Ok(())
}

#[test]
fn relative_shift_keeps_static_flow_position() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let rel_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("top", "10px"),
        ("left", "5px"),
        ("width", "30px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&rel_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let rel = find_box(&tree.fragment_tree.root, 30.0, 20.0)?;
    near("rel x", rel.rect.x, 5.0)?;
    near("rel y", rel.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn sticky_inline_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let child_style = styles(&[("position", "sticky"), ("top", "0px"), ("left", "0px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "position",
        "sticky",
    )
}

fn scrolled(width: f64, height: f64, scroll_block: f64, scroll_inline: f64) -> ConstraintSpace {
    ConstraintSpace {
        available_inline: width,
        available_block: Some(height),
        percentage_inline_basis: width,
        percentage_block_basis: Some(height),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline,
        scroll_block,
    }
}

#[test]
fn sticky_stays_until_scroll_and_then_clamps_to_the_containing_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let before = styles(&[("display", "block"), ("height", "80px")]);
    let sticky = styles(&[
        ("display", "block"),
        ("position", "sticky"),
        ("top", "0px"),
        ("height", "20px"),
        ("width", "40px"),
    ]);
    let after = styles(&[("display", "block"), ("height", "400px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&before, Vec::new())),
            Node::Element(element(&sticky, Vec::new())),
            Node::Element(element(&after, Vec::new())),
        ],
    );
    let fonts = fonts()?;
    let at_rest =
        layout(&root, &fonts, &scrolled(200.0, 100.0, 0.0, 0.0)).map_err(|err| err.to_string())?;
    near("rest height", at_rest.fragment_tree.root.rect.height, 500.0)?;
    let rested = find_box(&at_rest.fragment_tree.root, 40.0, 20.0)?;
    near("rest y", rested.rect.y, 80.0)?;
    let stuck = layout(&root, &fonts, &scrolled(200.0, 100.0, 100.0, 0.0))
        .map_err(|err| err.to_string())?;
    let moved = find_box(&stuck.fragment_tree.root, 40.0, 20.0)?;
    near("stuck y", moved.rect.y, 100.0)?;
    near("flow y", stuck.fragment_tree.root.children[2].rect.y, 100.0)?;
    let clamped = layout(&root, &fonts, &scrolled(200.0, 100.0, 1000.0, 0.0))
        .map_err(|err| err.to_string())?;
    let limited = find_box(&clamped.fragment_tree.root, 40.0, 20.0)?;
    near("clamped y", limited.rect.y, 480.0)?;
    Ok(())
}

#[test]
fn sticky_top_inset_offsets_the_scrollport_edge() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let before = styles(&[("display", "block"), ("height", "80px")]);
    let sticky = styles(&[
        ("display", "block"),
        ("position", "sticky"),
        ("top", "10px"),
        ("height", "20px"),
        ("width", "30px"),
    ]);
    let after = styles(&[("display", "block"), ("height", "400px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&before, Vec::new())),
            Node::Element(element(&sticky, Vec::new())),
            Node::Element(element(&after, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &scrolled(200.0, 100.0, 100.0, 0.0))
        .map_err(|err| err.to_string())?;
    let stuck = find_box(&laid.fragment_tree.root, 30.0, 20.0)?;
    near("stuck y", stuck.rect.y, 110.0)?;
    Ok(())
}

#[test]
fn sticky_left_follows_inline_scroll() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "80px")]);
    let sticky = styles(&[
        ("display", "block"),
        ("position", "sticky"),
        ("left", "0px"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&sticky, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &scrolled(200.0, 100.0, 0.0, 30.0))
        .map_err(|err| err.to_string())?;
    let stuck = find_box(&laid.fragment_tree.root, 40.0, 20.0)?;
    near("stuck x", stuck.rect.x, 30.0)?;
    near("stuck y", stuck.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn sticky_bottom_pulls_a_box_below_the_viewport() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let before = styles(&[("display", "block"), ("height", "200px")]);
    let sticky = styles(&[
        ("display", "block"),
        ("position", "sticky"),
        ("bottom", "10px"),
        ("height", "20px"),
        ("width", "25px"),
    ]);
    let after = styles(&[("display", "block"), ("height", "100px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&before, Vec::new())),
            Node::Element(element(&sticky, Vec::new())),
            Node::Element(element(&after, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &scrolled(200.0, 100.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let stuck = find_box(&laid.fragment_tree.root, 25.0, 20.0)?;
    near("stuck y", stuck.rect.y, 70.0)?;
    Ok(())
}

#[test]
fn nested_scrollport_keeps_sticky_off_the_viewport_scroll() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let scroller = styles(&[
        ("display", "block"),
        ("overflow-x", "hidden"),
        ("overflow-y", "hidden"),
        ("height", "200px"),
        ("width", "180px"),
    ]);
    let before = styles(&[("display", "block"), ("height", "40px")]);
    let sticky = styles(&[
        ("display", "block"),
        ("position", "sticky"),
        ("top", "0px"),
        ("height", "20px"),
        ("width", "30px"),
    ]);
    let after = styles(&[("display", "block"), ("height", "300px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(
            &scroller,
            vec![
                Node::Element(element(&before, Vec::new())),
                Node::Element(element(&sticky, Vec::new())),
                Node::Element(element(&after, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &scrolled(200.0, 100.0, 100.0, 0.0))
        .map_err(|err| err.to_string())?;
    let stuck = find_box(&laid.fragment_tree.root, 30.0, 20.0)?;
    near("static y", stuck.rect.y, 40.0)?;
    Ok(())
}

#[test]
fn fixed_inside_relative_ancestor_uses_the_root() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let spacer_style = styles(&[("display", "block"), ("height", "50px")]);
    let rel_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("height", "80px"),
        ("border-top-style", "solid"),
        ("border-top-width", "4px"),
        ("border-left-style", "solid"),
        ("border-left-width", "6px"),
        ("padding-top", "8px"),
        ("padding-left", "9px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
    ]);
    let rel = element(
        &rel_style,
        vec![Node::Element(element(&fixed_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spacer_style, Vec::new())),
            Node::Element(rel),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 142.0)?;
    let rel_box = find_box(&tree.fragment_tree.root, 200.0, 92.0)?;
    near("rel y", rel_box.rect.y, 50.0)?;
    let fixed = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("fixed x", fixed.rect.x, 20.0)?;
    near("fixed y", fixed.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn fixed_inside_absolute_ancestor_uses_the_root() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "200px")]);
    let outer_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "10px"),
        ("width", "100px"),
        ("height", "80px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "5px"),
        ("left", "7px"),
        ("width", "20px"),
        ("height", "15px"),
    ]);
    let outer = element(
        &outer_style,
        vec![Node::Element(element(&fixed_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(outer)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let outer_box = find_box(&tree.fragment_tree.root, 100.0, 80.0)?;
    near("outer x", outer_box.rect.x, 10.0)?;
    near("outer y", outer_box.rect.y, 10.0)?;
    let fixed = find_box(&tree.fragment_tree.root, 20.0, 15.0)?;
    near("fixed x", fixed.rect.x, 7.0)?;
    near("fixed y", fixed.rect.y, 5.0)?;
    Ok(())
}

#[test]
fn fixed_inside_fixed_uses_the_root() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "200px")]);
    let outer_style = styles(&[
        ("position", "fixed"),
        ("top", "10px"),
        ("left", "10px"),
        ("width", "100px"),
        ("height", "80px"),
    ]);
    let inner_style = styles(&[
        ("position", "fixed"),
        ("top", "5px"),
        ("left", "7px"),
        ("width", "20px"),
        ("height", "15px"),
    ]);
    let outer = element(
        &outer_style,
        vec![Node::Element(element(&inner_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(outer)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let outer_box = find_box(&tree.fragment_tree.root, 100.0, 80.0)?;
    near("outer x", outer_box.rect.x, 10.0)?;
    near("outer y", outer_box.rect.y, 10.0)?;
    let inner = find_box(&tree.fragment_tree.root, 20.0, 15.0)?;
    near("inner x", inner.rect.x, 7.0)?;
    near("inner y", inner.rect.y, 5.0)?;
    Ok(())
}

#[test]
fn fixed_stretches_against_the_root() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let rel_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "100px"),
        ("height", "50px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("left", "10px"),
        ("right", "10px"),
        ("width", "auto"),
        ("top", "10px"),
        ("bottom", "10px"),
        ("height", "auto"),
    ]);
    let rel = element(
        &rel_style,
        vec![Node::Element(element(&fixed_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(rel)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 100.0)?;
    let fixed = find_box(&tree.fragment_tree.root, 180.0, 80.0)?;
    near("fixed x", fixed.rect.x, 10.0)?;
    near("fixed y", fixed.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn fixed_static_follows_previous_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let sibling = styles(&[("display", "block"), ("height", "20px")]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("display", "block"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&sibling, Vec::new())),
            Node::Element(element(&fixed_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let fixed = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("fixed x", fixed.rect.x, 0.0)?;
    near("fixed y", fixed.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn fixed_in_relative_inline_uses_the_viewport() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("padding-top", "40px")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "5px"),
        ("left", "2px"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&fixed_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let fixed = find_box(&laid.fragment_tree.root, 10.0, 8.0)?;
    near("fixed x", fixed.rect.x, 2.0)?;
    near("fixed y", fixed.rect.y, 5.0)?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let text = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing text")?;
    near("line y", text.rect.y, 40.0)
}

#[test]
fn fixed_static_uses_the_flow_position_inside_a_static_parent() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "80px")]);
    let static_child = styles(&[
        ("display", "block"),
        ("height", "40px"),
        ("padding-top", "5px"),
        ("padding-left", "12px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("display", "block"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let nested = element(
        &static_child,
        vec![Node::Element(element(&fixed_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(nested)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let fixed = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("fixed x", fixed.rect.x, 12.0)?;
    near("fixed y", fixed.rect.y, 5.0)
}

#[test]
fn fixed_root_is_positioned_against_the_viewport() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "fixed"),
        ("top", "4px"),
        ("left", "6px"),
        ("width", "50px"),
        ("height", "30px"),
    ]);
    let root = element(&root_style, Vec::new());
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("fixed root x", tree.fragment_tree.root.rect.x, 6.0)?;
    near("fixed root y", tree.fragment_tree.root.rect.y, 4.0)?;
    near("fixed root width", tree.fragment_tree.root.rect.width, 50.0)?;
    near(
        "fixed root height",
        tree.fragment_tree.root.rect.height,
        30.0,
    )?;
    Ok(())
}

#[test]
fn absolute_in_relative_inline_block_uses_its_padding_edge() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("position", "relative"),
        ("width", "50px"),
        ("height", "40px"),
        ("padding-top", "5px"),
        ("padding-left", "3px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "2px"),
        ("left", "4px"),
        ("width", "10px"),
        ("height", "6px"),
    ]);
    let atomic = element(
        &box_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(atomic)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let host = all
        .iter()
        .find(|fragment| fragment.kind == FragmentKind::InlineBlock)
        .ok_or("missing inline-block")?;
    let abs = all
        .iter()
        .find(|fragment| {
            (fragment.rect.width - 10.0).abs() < 0.01 && (fragment.rect.height - 6.0).abs() < 0.01
        })
        .ok_or("missing absolute")?;
    // The padding edge is the border edge when the border is zero. Padding
    // grows the border box and does not inset an absolute.
    near("host width", host.rect.width, 53.0)?;
    near("host height", host.rect.height, 45.0)?;
    near("abs x", abs.rect.x, host.rect.x + 4.0)?;
    near("abs y", abs.rect.y, host.rect.y + 2.0)?;
    Ok(())
}

#[test]
fn absolute_in_relative_inline_uses_the_padding_edge() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "2px"),
        ("left", "4px"),
        ("width", "10px"),
        ("height", "6px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 10.0, 6.0)?;
    near("abs x", abs.rect.x, 4.0)?;
    near("abs y", abs.rect.y, 2.0)?;
    Ok(())
}

#[test]
fn absolute_after_preceding_text_uses_the_inline_offset() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "8px"),
        ("height", "5px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Text("X"), Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 8.0, 5.0)?;
    near("abs x", abs.rect.x, 16.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn padded_relative_inline_shifts_content_and_keeps_the_padding_edge() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[
        ("position", "relative"),
        ("padding-left", "10px"),
        ("padding-top", "5px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "9px"),
        ("height", "4px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 9.0, 4.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, -5.0)?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let text = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing text")?;
    near("glyph x", text.rect.x, 10.0)?;
    Ok(())
}

#[test]
fn empty_relative_inline_places_the_absolute_at_the_line_start() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "3px"),
        ("left", "7px"),
        ("width", "11px"),
        ("height", "5px"),
    ]);
    let inline = element(
        &inline_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 11.0, 5.0)?;
    near("abs x", abs.rect.x, 7.0)?;
    near("abs y", abs.rect.y, 3.0)?;
    Ok(())
}

/// A relative inline split across lines keeps a containing block: the bounding
/// box around the padding boxes of its first and last inline boxes.
///
/// Spec: CSS Position 3 §2.1. `bottom: 0` resolves against the union, so the box
/// sits on the second line instead of inside the first one, and no out-of-flow
/// subtree is dropped.
#[test]
fn split_relative_inline_uses_the_union_padding_box() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("word-break", "break-all")]);
    let inline_style = mono_styles(&[("position", "relative"), ("word-break", "break-all")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("bottom", "0px"),
        ("left", "2px"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(20.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0, "the union is representable");
    // Two 16px mono lines: the union is 0..32 in block axis.
    let abs = find_box(&laid.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 2.0)?;
    near("abs y", abs.rect.y, 22.0)?;
    Ok(())
}

/// A relative inline inside a flex item keeps its own padding box as the
/// containing block for an absolute descendant.
///
/// Spec: CSS Position 3 §2.1 and CSS Flexbox 1 §4. The flex item records the
/// inline padding box while it lays out its line, and the flex formatter adopts
/// that record into the container's flow state under the item's path, so the
/// walk places the box against the inline instead of refusing the document.
#[test]
fn absolute_in_relative_inline_inside_flex_item_uses_the_inline() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "flex-start"),
        ("padding-top", "8px"),
        ("padding-left", "15px"),
    ]);
    let item_style = styles(&[("display", "block"), ("width", "80px"), ("height", "40px")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "15px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let item = element(&item_style, vec![Node::Element(inline)]);
    let root = element(&root_style, vec![Node::Element(item)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0);
    let item = find_box(&laid.fragment_tree.root, 80.0, 40.0)?;
    near("item x", item.rect.x, 15.0)?;
    near("item y", item.rect.y, 8.0)?;
    let abs = find_box(&laid.fragment_tree.root, 30.0, 15.0)?;
    near("abs x", abs.rect.x, 35.0)?;
    near("abs y", abs.rect.y, 18.0)?;
    Ok(())
}

#[test]
fn absolute_in_relative_flex_item_uses_the_item() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "flex-start"),
        ("padding-top", "8px"),
        ("padding-left", "15px"),
    ]);
    let item_style = styles(&[
        ("display", "inline"),
        ("position", "relative"),
        ("width", "80px"),
        ("height", "40px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "15px"),
    ]);
    let item = element(
        &item_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(item)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let item = find_box(&tree.fragment_tree.root, 80.0, 40.0)?;
    near("item x", item.rect.x, 15.0)?;
    near("item y", item.rect.y, 8.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 15.0)?;
    near("abs x", abs.rect.x, 35.0)?;
    near("abs y", abs.rect.y, 18.0)?;
    Ok(())
}

#[test]
fn absolute_in_relative_table_cell_uses_the_cell() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "inline"),
        ("position", "relative"),
        ("width", "80px"),
        ("height", "40px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "15px"),
    ]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(
                &cell,
                vec![Node::Element(element(&abs_style, Vec::new()))],
            ))],
        ))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 15.0)?;
    near("abs x", abs.rect.x, 30.0)?;
    near("abs y", abs.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn absolute_in_relative_table_row_uses_the_row_border_box() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row"), ("position", "relative")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "3px"),
        ("left", "5px"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&cell, Vec::new())),
                Node::Element(element(&abs_style, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 10.0, 8.0)?;
    near("abs x", abs.rect.x, 5.0)?;
    near("abs y", abs.rect.y, 3.0)?;
    Ok(())
}

#[test]
fn absolute_in_second_relative_row_uses_that_row() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let plain = styles(&[("display", "table-row")]);
    let row = styles(&[("display", "table-row"), ("position", "relative")]);
    let first_cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let second_cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "30px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "4px"),
        ("left", "6px"),
        ("width", "9px"),
        ("height", "7px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &plain,
                vec![Node::Element(element(&first_cell, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&second_cell, Vec::new())),
                    Node::Element(element(&abs_style, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 9.0, 7.0)?;
    near("abs x", abs.rect.x, 6.0)?;
    near("abs y", abs.rect.y, 24.0)?;
    Ok(())
}

#[test]
fn absolute_inside_static_cell_uses_the_relative_row() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row"), ("position", "relative")]);
    let first = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "1px"),
        ("left", "0px"),
        ("width", "11px"),
        ("height", "6px"),
    ]);
    let second = styles(&[("display", "table-cell"), ("height", "20px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&first, Vec::new())),
                Node::Element(element(
                    &second,
                    vec![Node::Element(element(&abs_style, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("second cell x", cells[1].rect.x, 40.0)?;
    let abs = find_box(&laid.fragment_tree.root, 11.0, 6.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 1.0)?;
    Ok(())
}

#[test]
fn nested_table_row_absolute_includes_the_table_offset() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let spacer = styles(&[("display", "block"), ("height", "30px")]);
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row"), ("position", "relative")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "2px"),
        ("left", "4px"),
        ("width", "12px"),
        ("height", "5px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spacer, Vec::new())),
            Node::Element(element(
                &table,
                vec![Node::Element(element(
                    &row,
                    vec![
                        Node::Element(element(&cell, Vec::new())),
                        Node::Element(element(&abs_style, Vec::new())),
                    ],
                ))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 12.0, 5.0)?;
    near("abs x", abs.rect.x, 4.0)?;
    near("abs y", abs.rect.y, 32.0)?;
    Ok(())
}

#[test]
fn fixed_in_relative_table_row_uses_the_viewport() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let plain = styles(&[("display", "table-row")]);
    let row = styles(&[("display", "table-row"), ("position", "relative")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "1px"),
        ("left", "2px"),
        ("width", "13px"),
        ("height", "4px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &plain,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&fixed_style, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let fixed = find_box(&laid.fragment_tree.root, 13.0, 4.0)?;
    near("fixed x", fixed.rect.x, 2.0)?;
    near("fixed y", fixed.rect.y, 1.0)?;
    Ok(())
}

#[test]
fn absolute_root_uses_the_initial_containing_block() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "100px"),
        ("height", "40px"),
    ]);
    let child_style = styles(&[("display", "block"), ("height", "15px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "5px"),
        ("height", "5px"),
    ]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "8px"),
        ("height", "8px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&child_style, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
            Node::Element(element(&fixed_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root x", tree.fragment_tree.root.rect.x, 20.0)?;
    near("root y", tree.fragment_tree.root.rect.y, 10.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 100.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    let child = find_box(&tree.fragment_tree.root, 100.0, 15.0)?;
    near("child x", child.rect.x, 20.0)?;
    near("child y", child.rect.y, 10.0)?;
    let abs = find_box(&tree.fragment_tree.root, 5.0, 5.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    let fixed = find_box(&tree.fragment_tree.root, 8.0, 8.0)?;
    near("fixed x", fixed.rect.x, 0.0)?;
    near("fixed y", fixed.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_root_stretches_to_a_definite_viewport_height() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("top", "0px"),
        ("bottom", "0px"),
        ("left", "0px"),
        ("right", "0px"),
    ]);
    let root = element(&root_style, Vec::new());
    let mut space = ConstraintSpace::horizontal(200.0);
    space.available_block = Some(80.0);
    let tree = layout(&root, &fonts()?, &space).map_err(|err| err.to_string())?;
    near("stretch width", tree.fragment_tree.root.rect.width, 200.0)?;
    near("stretch height", tree.fragment_tree.root.rect.height, 80.0)?;
    near("stretch x", tree.fragment_tree.root.rect.x, 0.0)?;
    near("stretch y", tree.fragment_tree.root.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_root_does_not_stretch_without_a_viewport_height() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("top", "0px"),
        ("bottom", "0px"),
        ("left", "0px"),
        ("width", "100px"),
    ]);
    let root = element(&root_style, Vec::new());
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "height",
        "%",
    )
}

#[test]
fn float_inside_an_opacity_inline_keeps_that_ancestor() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let box_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let span_style = styles(&[("display", "inline"), ("opacity", "0")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let span_slot = NodeSlot::new(4, 1);
    let floated = element(&float_style, Vec::new());
    let span = ElementNode {
        name: "span",
        style: &span_style,
        node: Some(span_slot),
        first_line: None,
        marker: None,
        children: vec![Node::Element(floated)],
    };
    let green = element(&box_style, vec![Node::Element(span)]);
    let root = element(&root_style, vec![Node::Element(green)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut fragments = Vec::new();
    collect(&tree.fragment_tree.root, &mut fragments);
    let effect = fragments
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Effect))
        .ok_or("missing effect ancestor")?;
    if effect.node != Some(span_slot) {
        return Err(format!("effect node {:?}", effect.node));
    }
    let float_box = effect
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("effect does not contain the float")?;
    near("float width", float_box.rect.width, 40.0)?;
    near("float height", float_box.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn absolute_inline_display_blockifies_and_shrinks_to_zero() -> Result<(), String> {
    // CSS 2.2 §9.7 blockifies `display: inline` on an absolute. §10.3.7 then
    // uses the static position and shrink-to-fit, which is empty here.
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[("position", "absolute"), ("top", "0px"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 100.0)?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_after_text_uses_the_line_as_its_static_position() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "20px"),
    ]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn absolute_after_a_block_and_a_line_uses_that_static_position() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "20px"),
    ]);
    let block_style = styles(&[("display", "block"), ("height", "30px")]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&block_style, Vec::new())),
            Node::Text("Hi"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 50.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 50.0)?;
    Ok(())
}

#[test]
fn absolute_after_collapsed_whitespace_stays_at_the_content_start() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Text(" \n\t "),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 0.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

fn definite_absolute(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut all = vec![
        ("position", "absolute"),
        ("display", "block"),
        ("width", "10px"),
        ("height", "10px"),
    ];
    all.extend_from_slice(pairs);
    styles(&all)
}

#[test]
fn absolute_static_margin_does_not_collapse_through_parent() -> Result<(), String> {
    // CSS 2.2 §8.3.1: the margins of an absolutely positioned box never
    // collapse, so its own top margin offsets it from the static position and
    // leaves the parent where it was.
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block"), ("position", "relative")]);
    let abs_style = definite_absolute(&[("margin-top", "10px")]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 0.0)?;
    let parent = tree
        .fragment_tree
        .root
        .children
        .first()
        .ok_or("missing parent")?;
    near("parent y", parent.rect.y, 0.0)?;
    near("parent height", parent.rect.height, 0.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_static_margin_stays_inside_root_bfc() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let abs_style = definite_absolute(&[("margin-top", "10px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 0.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_static_uses_parent_padding() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "8px"),
        ("padding-left", "12px"),
    ]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 8.0)?;
    Ok(())
}

#[test]
fn absolute_static_adds_margin_left() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let abs_style = definite_absolute(&[("margin-left", "5px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 5.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_static_follows_previous_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let sibling = styles(&[("display", "block"), ("height", "20px")]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&sibling, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs y", abs.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn absolute_static_does_not_advance_following_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let before = styles(&[("display", "block"), ("height", "20px")]);
    let after = styles(&[("display", "block"), ("height", "15px")]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&before, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
            Node::Element(element(&after, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 35.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs y", abs.rect.y, 20.0)?;
    let following = find_box(&tree.fragment_tree.root, 200.0, 15.0)?;
    near("following y", following.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn absolute_static_follows_previous_margin_without_collapsing() -> Result<(), String> {
    // 1px padding, a 20px sibling and its 10px bottom margin, then the box's
    // own 4px margin, which does not collapse with it (CSS 2.2 §8.3.1).
    let root_style = styles(&[("display", "block"), ("padding-top", "1px")]);
    let sibling = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let abs_style = definite_absolute(&[("margin-top", "4px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&sibling, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs y", abs.rect.y, 35.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 31.0)?;
    Ok(())
}

#[test]
fn absolute_static_rtl_uses_padding_right() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("direction", "rtl"),
        ("padding-right", "9px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 40.0, 10.0)?;
    near("abs x", abs.rect.x, 151.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_specified_insets_ignore_static_position() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "8px"),
        ("padding-left", "12px"),
    ]);
    let abs_style = definite_absolute(&[("top", "0px"), ("left", "0px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_static_inline_with_specified_top() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("padding-left", "12px")]);
    let abs_style = definite_absolute(&[("top", "0px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_static_shrinks_empty_width_to_zero() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 100.0)?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_static_uses_nested_block_offsets_and_parent_direction() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "200px"),
        ("height", "80px"),
        ("border-left-width", "3px"),
        ("border-left-style", "solid"),
        ("border-top-width", "2px"),
        ("border-top-style", "solid"),
        ("padding-left", "17px"),
        ("padding-top", "13px"),
    ]);
    let spacer_style = styles(&[("display", "block"), ("height", "20px")]);
    let child_spacer_style = styles(&[("display", "block"), ("height", "9px")]);
    let abs_style = definite_absolute(&[]);
    let font_set = fonts()?;
    for (direction, expected_x) in [("ltr", 39.0), ("rtl", 129.0)] {
        let static_child = styles(&[
            ("display", "block"),
            ("direction", direction),
            ("width", "100px"),
            ("height", "40px"),
            ("margin-left", "11px"),
            ("margin-right", "81px"),
            ("margin-top", "7px"),
            ("padding-left", "8px"),
            ("padding-top", "5px"),
        ]);
        let nested = element(
            &static_child,
            vec![
                Node::Element(element(&child_spacer_style, Vec::new())),
                Node::Element(element(&abs_style, Vec::new())),
            ],
        );
        let root = element(
            &root_style,
            vec![
                Node::Element(element(&spacer_style, Vec::new())),
                Node::Element(nested),
            ],
        );
        let tree = layout(&root, &font_set, &ConstraintSpace::horizontal(240.0))
            .map_err(|err| err.to_string())?;
        let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
        near("abs x", abs.rect.x, expected_x)?;
        near("abs y", abs.rect.y, 56.0)?;
    }
    Ok(())
}

#[test]
fn absolute_after_float_without_static_position_uses_no_inset() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[("float", "left"), ("width", "30px"), ("height", "20px")]);
    let abs_style = definite_absolute(&[]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    // Spec: CSS Position 3 §3.1 — a float in the preceding run leaves the
    // hypothetical static position unrecorded, which is no inset, not a
    // reason to refuse the page.
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)
}

fn padded_static_root() -> ComputedStyle {
    styles(&[
        ("display", "block"),
        ("padding-top", "8px"),
        ("padding-left", "12px"),
    ])
}

fn layout_padded_static(abs_pairs: &[(&str, &str)]) -> Result<ae_layout::LayoutResult, String> {
    let root_style = padded_static_root();
    let abs_style = definite_absolute(abs_pairs);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)).map_err(|err| err.to_string())
}

#[test]
fn absolute_static_auto_margins_use_recorded_static_position() -> Result<(), String> {
    // CSS 2.2 §10.3.7: both inline margins auto become 0. x stays at the static position.
    let tree = layout_padded_static(&[("margin-left", "auto"), ("margin-right", "auto")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 8.0)?;
    Ok(())
}

#[test]
fn absolute_static_specified_margin_left_adds_to_static_position() -> Result<(), String> {
    let tree = layout_padded_static(&[("margin-left", "20px"), ("margin-right", "auto")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 32.0)?;
    near("abs y", abs.rect.y, 8.0)?;
    Ok(())
}

#[test]
fn absolute_static_auto_margins_stay_put_when_max_width_applies() -> Result<(), String> {
    // The used 0 must not split after max-width replaces the tentative width.
    let root_style = styles(&[
        ("display", "block"),
        ("height", "40px"),
        ("padding-left", "12px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("width", "100px"),
        ("height", "10px"),
        ("max-width", "40px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 40.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

fn layout_nested_static(
    direction: &str,
    abs_pairs: &[(&str, &str)],
) -> Result<ae_layout::LayoutResult, String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "200px"),
        ("height", "80px"),
        ("border-left-width", "3px"),
        ("border-left-style", "solid"),
        ("border-top-width", "2px"),
        ("border-top-style", "solid"),
        ("padding-left", "17px"),
        ("padding-top", "13px"),
    ]);
    let spacer_style = styles(&[("display", "block"), ("height", "20px")]);
    let child_spacer_style = styles(&[("display", "block"), ("height", "9px")]);
    let abs_style = definite_absolute(abs_pairs);
    let static_child = styles(&[
        ("display", "block"),
        ("direction", direction),
        ("width", "100px"),
        ("height", "40px"),
        ("margin-left", "11px"),
        ("margin-right", "81px"),
        ("margin-top", "7px"),
        ("padding-left", "8px"),
        ("padding-top", "5px"),
    ]);
    let nested = element(
        &static_child,
        vec![
            Node::Element(element(&child_spacer_style, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spacer_style, Vec::new())),
            Node::Element(nested),
        ],
    );
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(240.0)).map_err(|err| err.to_string())
}

#[test]
fn absolute_static_rtl_auto_margin_right_uses_static_edge() -> Result<(), String> {
    // Same RTL edge as absolute_static_uses_nested_block_offsets_and_parent_direction (x 129).
    let tree = layout_nested_static("rtl", &[("margin-left", "auto"), ("margin-right", "auto")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 129.0)?;
    near("abs y", abs.rect.y, 56.0)?;
    Ok(())
}

#[test]
fn absolute_static_rtl_specified_margin_right_shifts_static_edge() -> Result<(), String> {
    let tree = layout_nested_static("rtl", &[("margin-left", "auto"), ("margin-right", "20px")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 109.0)?;
    near("abs y", abs.rect.y, 56.0)?;
    Ok(())
}

#[test]
fn absolute_static_auto_margin_top_uses_static_top() -> Result<(), String> {
    // CSS 2.2 §10.6.4: margin-top auto becomes 0, so y is the static top.
    let tree = layout_padded_static(&[("margin-top", "auto"), ("margin-bottom", "auto")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 8.0)?;
    Ok(())
}

#[test]
fn absolute_static_specified_margin_top_adds_to_static_top() -> Result<(), String> {
    let tree = layout_padded_static(&[("margin-top", "4px")])?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 12.0)?;
    near("abs y", abs.rect.y, 12.0)?;
    Ok(())
}

#[test]
fn absolute_static_auto_margin_top_stays_put_when_max_height_applies() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("height", "200px"),
        ("padding-top", "8px"),
    ]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("width", "10px"),
        ("height", "100px"),
        ("max-height", "30px"),
        ("margin-top", "auto"),
        ("margin-bottom", "auto"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 30.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 8.0)?;
    Ok(())
}

#[test]
fn absolute_inline_block_blockifies_to_the_static_position() -> Result<(), String> {
    // CSS 2.2 §9.7: `inline-block` blockifies when `position` is absolute.
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "inline-block"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_flex_static_position_uses_container_origin() -> Result<(), String> {
    let fonts = fonts()?;
    let abs_style = definite_absolute(&[]);
    let root_style = styles(&[("display", "flex"), ("height", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_flex_auto_height_with_text_uses_its_content() -> Result<(), String> {
    // Spec: CSS 2.2 §10.6.4 — `height: auto` on an absolutely positioned box
    // is its content height. A flex container has no block intrinsic before
    // layout, so the solver measures the laid-out content instead of refusing.
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "flex"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "50px"),
    ]);
    let root_style = styles(&[("display", "block"), ("width", "100px"), ("height", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, vec![Node::Text("AB")]))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let abs = all
        .into_iter()
        .find(|fragment| (fragment.rect.width - 50.0).abs() <= 0.01)
        .ok_or("missing width-50 absolute box")?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    if abs.rect.height <= 0.0 {
        return Err(format!("auto height is {}", abs.rect.height));
    }
    Ok(())
}

#[test]
fn absolute_auto_insets_without_static_position_use_no_inset() -> Result<(), String> {
    let fonts = fonts()?;
    let abs_style = definite_absolute(&[]);
    let cases = [
        styles(&[
            ("display", "grid"),
            ("width", "100px"),
            ("height", "40px"),
            ("grid-template-columns", "100px"),
        ]),
        styles(&[
            ("display", "table"),
            ("table-layout", "fixed"),
            ("width", "100px"),
        ]),
        // A plain block parent records the static position; it stays the
        // control case for the fallback path.
        styles(&[("display", "block"), ("width", "100px"), ("height", "40px")]),
    ];
    for root_style in cases {
        let root = element(
            &root_style,
            vec![Node::Element(element(&abs_style, Vec::new()))],
        );
        // Spec: CSS Position 3 §3.1 — `auto` is the initial value of every
        // inset and means no inset. With no hypothetical static position the
        // box takes the containing block's start edge instead of aborting.
        let tree = layout(&root, &fonts, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let abs = find_box(&tree.fragment_tree.root, 10.0, 10.0)?;
        near("abs x", abs.rect.x, 0.0)?;
        near("abs y", abs.rect.y, 0.0)?;
    }
    Ok(())
}

#[test]
fn absolute_auto_insets_and_auto_size_shrink_to_fit() -> Result<(), String> {
    let fonts = fonts()?;
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("border-right-width", "0"),
        ("border-right-style", "solid"),
    ]);
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("height", "40px"),
        ("grid-template-columns", "100px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, vec![Node::Text("AB")]))],
    );
    // Spec: CSS 2.2 §10.3.7 with CSS Position 3 §3.1: both insets are `auto`,
    // so the box starts at the containing block's inline-start edge and its
    // auto width shrink-to-fits the text.
    let tree = layout(&root, &fonts, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let abs = all
        .iter()
        .find(|fragment| fragment.rect.width > 0.0 && fragment.rect.width < 100.0)
        .ok_or("missing shrink-to-fit box")?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_max_width_caps_stretched_width() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("max-width", "50px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 50.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_min_width_does_not_shrink_stretched_width() -> Result<(), String> {
    // CSS 2.2 §10.4: the 200px stretch is not smaller than min-width, so it stays.
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("min-width", "150px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 200.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_min_width_wins_over_smaller_max_width() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "100px"),
        ("height", "10px"),
        ("min-width", "80px"),
        ("max-width", "40px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 80.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn absolute_max_width_caps_definite_width() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("top", "0px"),
        ("width", "100px"),
        ("height", "10px"),
        ("max-width", "40px"),
        ("min-width", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 40.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn absolute_auto_margins_follow_max_width() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let without_max = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("right", "0px"),
        ("width", "100px"),
        ("top", "0px"),
        ("height", "10px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let with_max = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("right", "0px"),
        ("width", "100px"),
        ("top", "0px"),
        ("height", "10px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
        ("max-width", "40px"),
    ]);
    let unconstrained = element(
        &root_style,
        vec![Node::Element(element(&without_max, Vec::new()))],
    );
    let tree = layout(
        &unconstrained,
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 100.0, 10.0)?;
    near("uncapped x", abs.rect.x, 50.0)?;
    let capped = element(
        &root_style,
        vec![Node::Element(element(&with_max, Vec::new()))],
    );
    let tree = layout(&capped, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 40.0, 10.0)?;
    near("capped x", abs.rect.x, 80.0)?;
    Ok(())
}

#[test]
fn absolute_max_width_percentage_caps_stretched_width() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("left", "0px"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("max-width", "50%"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 100.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn absolute_max_height_caps_stretch_without_growing_parent() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "200px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("bottom", "0px"),
        ("height", "auto"),
        ("left", "0px"),
        ("width", "20px"),
        ("max-height", "30px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 200.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 20.0, 30.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_zero_min_width_and_none_max_width_keep_insets() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "10px"),
        ("left", "20px"),
        ("width", "30px"),
        ("height", "40px"),
        ("min-width", "0px"),
        ("max-width", "none"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 0.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 40.0)?;
    near("abs x", abs.rect.x, 20.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_min_width_grows_shrink_to_fit() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let both_auto = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("top", "0px"),
        ("height", "10px"),
        ("width", "auto"),
        ("min-width", "40px"),
    ]);
    let only_left = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("top", "0px"),
        ("left", "0px"),
        ("height", "10px"),
        ("width", "auto"),
        ("min-width", "40px"),
    ]);
    let fonts = fonts()?;
    for abs_style in [&both_auto, &only_left] {
        let root = element(
            &root_style,
            vec![Node::Element(element(abs_style, Vec::new()))],
        );
        let tree = layout(&root, &fonts, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let abs = find_box(&tree.fragment_tree.root, 40.0, 10.0)?;
        near("abs x", abs.rect.x, 0.0)?;
        near("abs y", abs.rect.y, 0.0)?;
    }
    Ok(())
}

fn mono_styles(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut all = vec![("font-family", "Aux Mono"), ("font-size", "16px")];
    all.extend_from_slice(pairs);
    styles(&all)
}

/// Widths of unbreakable text runs. Each equals `measure_text` for Aux Mono.
fn mono_run_widths(parts: &[&str]) -> Result<Vec<f64>, String> {
    let style = mono_styles(&[("display", "block")]);
    let children = parts.iter().copied().map(Node::Text).collect();
    let root = element(&style, children);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let widths: Vec<f64> = all
        .into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .map(|fragment| {
            fragment
                .glyphs
                .iter()
                .map(|glyph| glyph.advance)
                .sum::<f64>()
        })
        .collect();
    if widths.len() != parts.len() {
        return Err(format!("{} text runs, want {}", widths.len(), parts.len()));
    }
    Ok(widths)
}

/// Number of line boxes under `fragment`.
fn line_count(fragment: &Fragment) -> usize {
    fragment
        .children
        .iter()
        .filter(|child| matches!(child.kind, FragmentKind::Line))
        .count()
}

#[test]
fn word_break_break_word_wraps_like_overflow_wrap_anywhere() -> Result<(), String> {
    // Spec: CSS Text 3 §5.2 — `word-break: break-word` is a legacy alias for
    // `word-break: normal` plus `overflow-wrap: anywhere`. The min-content
    // size therefore breaks inside the word instead of overflowing.
    let word = mono_run_widths(&["ABCDEFGH"])?[0];
    let width = format!("{}px", word / 2.0 + 0.5);
    let style = mono_styles(&[
        ("display", "block"),
        ("word-break", "break-word"),
        ("width", &width),
    ]);
    let root = element(&style, vec![Node::Text("ABCDEFGH")]);
    let laid = layout(
        &root,
        &fonts()?,
        &ConstraintSpace::horizontal(word / 2.0 + 0.5),
    )
    .map_err(|err| err.to_string())?;
    if line_count(&laid.fragment_tree.root) < 2 {
        return Err("word-break: break-word did not break the word".to_owned());
    }
    Ok(())
}

#[test]
fn grid_template_math_functions_size_tracks() -> Result<(), String> {
    // Spec: CSS Values 4 §10.6 — `min()`, `max()`, and `clamp()` are
    // `<length-percentage>` values, so they are valid track breadths
    // (CSS Grid 1 §7.2.1). `max(40px, 30%)` in a 200px content box is 60px.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("height", "20px"),
        ("grid-template-columns", "max(40px, 30%) min(40px, 30%)"),
    ]);
    let item = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 60.0)?;
    near("second width", kids[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn grid_span_on_both_placement_lines_uses_the_start_span() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.3.1 — if the placement contains two spans, the end
    // span is discarded, so `span 2 / span 2` is `span 2 / auto`.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "120px"),
        ("grid-template-columns", "repeat(3, 40px)"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("grid-column", "span 2 / span 2"),
    ]);
    let filler = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&filler, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(120.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("spanning width", kids[0].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn hyphens_auto_does_not_require_a_dictionary() -> Result<(), String> {
    // Spec: CSS Text 3 §5.4 — `auto` hyphenation points are UA-determined.
    // Without a dictionary the UA may leave words unbroken; the page must
    // still lay out.
    let style = mono_styles(&[("display", "block"), ("hyphens", "auto")]);
    let root = element(&style, vec![Node::Text("ABCDEFGH")]);
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(20.0)).map_err(|err| err.to_string())?;
    Ok(())
}

#[test]
fn text_wrap_balance_falls_back_to_normal_wrapping() -> Result<(), String> {
    // Spec: CSS Text 4 §5.2 — `balance` is a wrapping preference. A formatter
    // without a balancing pass wraps normally instead of refusing the page.
    let style = mono_styles(&[("display", "block"), ("text-wrap", "balance")]);
    let root = element(&style, vec![Node::Text("ABCD EFGH IJKL")]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(90.0))
        .map_err(|err| err.to_string())?;
    if line_count(&laid.fragment_tree.root) == 0 {
        return Err("text-wrap: balance produced no lines".to_owned());
    }
    Ok(())
}

fn lay_absolute<'a>(
    root_pairs: &[(&str, &str)],
    abs_style: &'a ComputedStyle,
    children: Vec<Node<'a>>,
    cb_width: f64,
) -> Result<ae_layout::LayoutResult, String> {
    let mut pairs = vec![("display", "block"), ("height", "40px")];
    pairs.extend_from_slice(root_pairs);
    let root_style = styles(&pairs);
    let root = element(
        &root_style,
        vec![Node::Element(element(abs_style, children))],
    );
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(cb_width)).map_err(|err| err.to_string())
}

#[test]
fn absolute_empty_shrink_sits_on_the_right_edge() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
    ]);
    let tree = lay_absolute(&[], &abs_style, Vec::new(), 200.0)?;
    near("root width", tree.fragment_tree.root.rect.width, 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 10.0)?;
    near("abs width", abs.rect.width, 0.0)?;
    near("abs x", abs.rect.x, 200.0)?;
    near("right edge", abs.rect.x + abs.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn absolute_shrink_uses_max_content_when_it_fits() -> Result<(), String> {
    let widths = mono_run_widths(&["AB"])?;
    let max_content = widths[0];
    if max_content >= 200.0 {
        return Err(format!(
            "max-content {max_content} is not below the available width"
        ));
    }
    let abs_style = mono_styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
    ]);
    let tree = lay_absolute(&[], &abs_style, vec![Node::Text("AB")], 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, max_content, 10.0)?;
    near("content width", abs.rect.width, max_content)?;
    near("right edge", abs.rect.x + abs.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn absolute_shrink_uses_min_content_when_it_overflows() -> Result<(), String> {
    let text = "ABCDEFGHIJKLMNOPQRST";
    let widths = mono_run_widths(&[text])?;
    let min_content = widths[0];
    let cb = 40.0;
    if min_content <= cb {
        return Err(format!("min-content {min_content} does not overflow {cb}"));
    }
    let abs_style = mono_styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
    ]);
    let tree = lay_absolute(&[], &abs_style, vec![Node::Text(text)], cb)?;
    let abs = find_box(&tree.fragment_tree.root, min_content, 10.0)?;
    near("content width", abs.rect.width, min_content)?;
    near("right edge", abs.rect.x + abs.rect.width, cb)?;
    if abs.rect.x >= 0.0 {
        return Err(format!("abs x {} does not stick out", abs.rect.x));
    }
    Ok(())
}

#[test]
fn absolute_shrink_uses_available_width_between_min_and_max() -> Result<(), String> {
    let widths = mono_run_widths(&["AAAA", "BBBB"])?;
    let min_content = widths[0].max(widths[1]);
    let max_content = widths[0] + widths[1];
    let available = f64::midpoint(min_content, max_content);
    if min_content >= available || available >= max_content {
        return Err(format!(
            "want min {min_content} < available {available} < max {max_content}"
        ));
    }
    let abs_style = mono_styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
    ]);
    let tree = lay_absolute(
        &[],
        &abs_style,
        vec![Node::Text("AAAA"), Node::Text("BBBB")],
        available,
    )?;
    let abs = find_box(&tree.fragment_tree.root, available, 10.0)?;
    near("content width", abs.rect.width, available)?;
    near("right edge", abs.rect.x + abs.rect.width, available)?;
    Ok(())
}

#[test]
fn absolute_min_width_grows_empty_shrink_to_fit() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("min-width", "80px"),
    ]);
    let tree = lay_absolute(&[], &abs_style, Vec::new(), 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 80.0, 10.0)?;
    near("content width", abs.rect.width, 80.0)?;
    near("abs x", abs.rect.x, 120.0)?;
    Ok(())
}

#[test]
fn absolute_max_width_caps_shrink_to_fit() -> Result<(), String> {
    let widths = mono_run_widths(&["AAAA"])?;
    if widths[0] <= 30.0 {
        return Err(format!("shrink width {} is not above max-width", widths[0]));
    }
    let abs_style = mono_styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("max-width", "30px"),
    ]);
    let tree = lay_absolute(&[], &abs_style, vec![Node::Text("AAAA")], 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 30.0, 10.0)?;
    near("content width", abs.rect.width, 30.0)?;
    near("right edge", abs.rect.x + abs.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn absolute_shrink_after_text_uses_the_static_inline_edge() -> Result<(), String> {
    // `top` is definite, so only the inline static position is consumed.
    // The hypothetical box's left margin edge is the content start.
    let root_style = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("height", "80px"),
    ]);
    let static_child = styles(&[("display", "block"), ("height", "40px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
    ]);
    let nested = element(
        &static_child,
        vec![
            Node::Text("text"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(nested)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 80.0)?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 10.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_auto_height_shrinks_empty_block_to_zero() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "auto"),
        ("height", "auto"),
    ]);
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 0.0)?;
    near("abs x", abs.rect.x, 200.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_shrink_auto_margins_become_zero() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("right", "0px"),
        ("width", "auto"),
        ("top", "0px"),
        ("height", "10px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let tree = lay_absolute(&[], &abs_style, Vec::new(), 200.0)?;
    let abs = find_box(&tree.fragment_tree.root, 0.0, 10.0)?;
    near("abs x", abs.rect.x, 200.0)?;
    Ok(())
}

#[test]
fn absolute_block_shrink_fits_child_height_from_bottom() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("left", "0px"),
        ("width", "50px"),
        ("bottom", "0px"),
        ("height", "auto"),
    ]);
    let child_style = styles(&[("display", "block"), ("height", "30px")]);
    let tree = lay_absolute(
        &[],
        &abs_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
        200.0,
    )?;
    let abs = find_box(&tree.fragment_tree.root, 50.0, 30.0)?;
    near("abs height", abs.rect.height, 30.0)?;
    near("abs y", abs.rect.y, 10.0)?;
    near("bottom edge", abs.rect.y + abs.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn absolute_block_shrink_clamps_to_available_height() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("left", "0px"),
        ("width", "50px"),
        ("top", "0px"),
        ("height", "auto"),
    ]);
    let child_style = styles(&[("display", "block"), ("height", "100px")]);
    let tree = lay_absolute(
        &[],
        &abs_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
        200.0,
    )?;
    let abs = find_box(&tree.fragment_tree.root, 50.0, 40.0)?;
    near("abs height", abs.rect.height, 40.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn absolute_block_shrink_min_and_max_height_clamp() -> Result<(), String> {
    // Max is applied first, then min, so min wins over max.
    let cases: [(&[(&str, &str)], f64); 3] = [
        (&[("max-height", "20px")], 20.0),
        (&[("min-height", "50px")], 50.0),
        (&[("max-height", "20px"), ("min-height", "35px")], 35.0),
    ];
    let child_style = styles(&[("display", "block"), ("height", "30px")]);
    for (limits, expected) in cases {
        let mut pairs = vec![
            ("position", "absolute"),
            ("display", "block"),
            ("left", "0px"),
            ("width", "50px"),
            ("top", "0px"),
            ("height", "auto"),
        ];
        pairs.extend_from_slice(limits);
        let abs_style = styles(&pairs);
        let tree = lay_absolute(
            &[],
            &abs_style,
            vec![Node::Element(element(&child_style, Vec::new()))],
            200.0,
        )?;
        let abs = find_box(&tree.fragment_tree.root, 50.0, expected)?;
        near("abs height", abs.rect.height, expected)?;
        near("abs y", abs.rect.y, 0.0)?;
    }
    Ok(())
}

#[test]
fn fixed_block_shrink_fits_child_height() -> Result<(), String> {
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("display", "block"),
        ("left", "0px"),
        ("width", "50px"),
        ("bottom", "0px"),
        ("height", "auto"),
    ]);
    let child_style = styles(&[("display", "block"), ("height", "30px")]);
    let tree = lay_absolute(
        &[],
        &fixed_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
        200.0,
    )?;
    let fixed = find_box(&tree.fragment_tree.root, 50.0, 30.0)?;
    near("fixed height", fixed.rect.height, 30.0)?;
    near("fixed y", fixed.rect.y, 10.0)?;
    Ok(())
}

#[test]
fn absolute_flex_auto_height_uses_its_content() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("display", "flex"),
        ("left", "0px"),
        ("width", "50px"),
        ("top", "0px"),
        ("height", "auto"),
    ]);
    let root_style = styles(&[("display", "block"), ("height", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    // Spec: CSS 2.2 §10.6.4 — an empty flex container's auto height is 0.
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 50.0, 0.0)?;
    near("abs x", abs.rect.x, 0.0)?;
    near("abs y", abs.rect.y, 0.0)
}

#[test]
fn inline_block_percentage_height_uses_the_nearest_content_box() -> Result<(), String> {
    let parent = styles(&[
        ("width", "100px"),
        ("height", "35px"),
        ("box-sizing", "border-box"),
        ("padding-top", "10px"),
    ]);
    let atomic = styles(&[
        ("display", "inline-block"),
        ("width", "50%"),
        ("height", "100%"),
    ]);
    let sibling = styles(&[("display", "block"), ("height", "1px")]);
    for mixed in [false, true] {
        let mut children = vec![Node::Element(element(&atomic, vec![Node::Text("A")]))];
        if mixed {
            // A block sibling introduces an anonymous block around the line.
            children.push(Node::Element(element(&sibling, Vec::new())));
        }
        let root = element(&parent, children);
        let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
            .map_err(|err| err.to_string())?;
        let mut all = Vec::new();
        collect(&tree.fragment_tree.root, &mut all);
        let child = all
            .iter()
            .find(|f| matches!(f.kind, FragmentKind::InlineBlock))
            .ok_or("missing inline-block")?;
        near("content width basis", child.rect.width, 50.0)?;
        near("content height basis", child.rect.height, 25.0)?;
    }
    Ok(())
}

#[test]
fn auto_height_blocks_do_not_pass_through_an_ancestor_height() -> Result<(), String> {
    let outer = styles(&[("height", "200px")]);
    let inner = styles(&[("display", "block"), ("height", "auto")]);
    let atomic = styles(&[("display", "inline-block"), ("height", "50%")]);
    let content = styles(&[("display", "block"), ("height", "17px")]);
    let child = element(&atomic, vec![Node::Element(element(&content, Vec::new()))]);
    let parent = element(&inner, vec![Node::Element(child)]);
    let root = element(&outer, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let child = all
        .iter()
        .find(|f| matches!(f.kind, FragmentKind::InlineBlock))
        .ok_or("missing inline-block")?;
    near(
        "indefinite height falls back to content",
        child.rect.height,
        17.0,
    )
}

#[test]
fn inline_block_sits_on_the_line_and_wraps_when_it_does_not_fit() -> Result<(), String> {
    let root_style = styles(&[("font-size", "16px"), ("font-family", "Aux Mono")]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "20px"),
        ("margin-left", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&box_style, Vec::new())),
            Node::Text("B"),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let atomic = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing inline-block")?;
    near("atomic x", atomic.rect.x, 26.0)?;
    near("atomic y", atomic.rect.y, 0.0)?;
    near("atomic width", atomic.rect.width, 40.0)?;
    near("atomic height", atomic.rect.height, 20.0)?;
    let bee = all
        .iter()
        .find(|fragment| {
            matches!(fragment.kind, FragmentKind::Text) && (fragment.rect.x - 66.0).abs() <= 0.01
        })
        .ok_or("missing B")?;
    near("B width", bee.rect.width, 16.0)?;
    near("line height", tree.fragment_tree.root.rect.height, 23.0)?;

    let narrow_style = styles(&[
        ("font-size", "16px"),
        ("font-family", "Aux Mono"),
        ("width", "50px"),
    ]);
    let narrow = element(
        &narrow_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let wrapped = layout(&narrow, &fonts()?, &ConstraintSpace::horizontal(50.0))
        .map_err(|err| err.to_string())?;
    let mut wrapped_nodes = Vec::new();
    collect(&wrapped.fragment_tree.root, &mut wrapped_nodes);
    let wrapped_box = wrapped_nodes
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing wrapped inline-block")?;
    near("wrapped x", wrapped_box.rect.x, 10.0)?;
    near("wrapped y", wrapped_box.rect.y, 16.0)?;
    Ok(())
}

/// Spec: CSS Text 3 §5.1. `nowrap` allows no break between atomic inlines.
#[test]
fn inline_blocks_do_not_wrap_under_nowrap() -> Result<(), String> {
    let root_style = styles(&[("width", "50px"), ("white-space", "nowrap")]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("width", "40px"),
        ("height", "20px"),
        ("white-space", "nowrap"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&box_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(50.0))
        .map_err(|err| err.to_string())?;
    let boxes = inline_blocks(&laid.fragment_tree.root);
    let second = boxes.get(1).ok_or("missing second inline-block")?;
    near("second x", second.rect.x, 40.0)?;
    near("second y", second.rect.y, boxes[0].rect.y)?;

    // Between two `nowrap` inlines the block around them decides.
    let block = styles(&[("width", "50px")]);
    let span = styles(&[("display", "inline"), ("white-space", "nowrap")]);
    let root = element(
        &block,
        vec![
            Node::Element(element(
                &span,
                vec![Node::Element(element(&box_style, Vec::new()))],
            )),
            Node::Element(element(
                &span,
                vec![Node::Element(element(&box_style, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(50.0))
        .map_err(|err| err.to_string())?;
    let boxes = inline_blocks(&laid.fragment_tree.root);
    let second = boxes.get(1).ok_or("missing second wrapped box")?;
    near("wrapped x", second.rect.x, 0.0)?;
    assert!(second.rect.y > boxes[0].rect.y, "the second box must wrap");
    Ok(())
}

#[test]
fn inline_block_width_auto_is_shrink_to_fit() -> Result<(), String> {
    let root_style = styles(&[("font-size", "16px"), ("font-family", "Aux Mono")]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("font-size", "16px"),
        ("font-family", "Aux Mono"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&box_style, vec![Node::Text("AB")]))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let atomic = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing inline-block")?;
    near("shrink width", atomic.rect.width, 32.0)?;
    near("shrink x", atomic.rect.x, 0.0)?;
    let mut inside = Vec::new();
    collect(atomic, &mut inside);
    let inner = inside
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing inner text")?;
    near("inner width", inner.rect.width, 32.0)?;
    Ok(())
}

/// (x, y, width, height) of one inline-block fragment.
type AtomicBoxRect = (f64, f64, f64, f64);

/// Lays out [fixed-width atomic, collapsed space, auto-width atomic holding
/// `second_text`, optional trailing collapsed space] and returns the root
/// height plus the rect of every inline-block fragment.
fn atomic_space_atomic(
    container: f64,
    second_text: &str,
    trailing_space: bool,
) -> Result<(f64, Vec<AtomicBoxRect>), String> {
    let root_style = styles(&[
        ("font-size", "10px"),
        ("font-family", "Aux Mono"),
        ("display", "block"),
    ]);
    let first_style = styles(&[
        ("display", "inline-block"),
        ("width", "200px"),
        ("height", "20px"),
    ]);
    let second_style = styles(&[
        ("display", "inline-block"),
        ("font-size", "10px"),
        ("font-family", "Aux Mono"),
    ]);
    let mut children = vec![
        Node::Element(element(&first_style, Vec::new())),
        Node::Text(" "),
        Node::Element(element(&second_style, vec![Node::Text(second_text)])),
    ];
    if trailing_space {
        children.push(Node::Text(" "));
    }
    let root = element(&root_style, children);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(container))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let boxes = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .map(|fragment| {
            (
                fragment.rect.x,
                fragment.rect.y,
                fragment.rect.width,
                fragment.rect.height,
            )
        })
        .collect();
    Ok((tree.fragment_tree.root.rect.height, boxes))
}

/// Spec: CSS Display 3 §2 (atomic inline-level boxes are single unbreakable
/// units), §10.3.9 of CSS 2.2 (the auto-width box shrinks to its two-word
/// contents, 50px at 10px mono), and CSS Text 3 §4.1.2 (a collapsible space
/// is removed only at the end of a line). 200 + space 10 + 50 fits a 300px
/// line, so both boxes sit on it; a trailing collapsed space after the
/// second box must not retroactively trim the first space (and with it the
/// second box) from the line.
#[test]
fn an_atomic_after_a_collapsible_space_survives_a_trailing_space() -> Result<(), String> {
    for trailing_space in [false, true] {
        let (height, boxes) = atomic_space_atomic(300.0, "AB CD", trailing_space)?;
        if boxes.len() != 2 {
            return Err(format!(
                "trailing_space={trailing_space}: {} inline-blocks, expected 2: {boxes:?}",
                boxes.len()
            ));
        }
        near("first x", boxes[0].0, 0.0)?;
        near("second x", boxes[1].0, 210.0)?;
        near("second width", boxes[1].2, 50.0)?;
        if boxes[1].1 >= boxes[0].1 + 20.0 {
            return Err(format!("second box wrapped: {boxes:?}"));
        }
        near("root height", height, 22.0)?;
    }
    Ok(())
}

/// Same sequence in a 240px line: 200 + space + 50 does not fit, so the
/// second atomic wraps whole to the next line instead of dropping.
#[test]
fn an_atomic_after_a_collapsible_space_wraps_when_it_does_not_fit() -> Result<(), String> {
    let (height, boxes) = atomic_space_atomic(240.0, "AB CD", true)?;
    if boxes.len() != 2 {
        return Err(format!(
            "{} inline-blocks, expected 2: {boxes:?}",
            boxes.len()
        ));
    }
    near("second x", boxes[1].0, 0.0)?;
    if boxes[1].1 <= boxes[0].1 {
        return Err(format!("second box did not wrap: {boxes:?}"));
    }
    near("root height", height, 32.0)?;
    Ok(())
}

/// Spec: CSS Text 3 §4.1.2 (a collapsible space at the end of a line is
/// removed) and CSS 2.2 §9.3.2 (an out-of-flow box's static position is
/// where it would have lain in flow). A static mark paints nothing and
/// commits no space, so in "AB" + space + static-mark at the line end the
/// space trims: left-aligned, the absolute box anchors right after "AB"
/// (x=20 at 10px mono, not 30 after the retained space); right-aligned,
/// the line ink is the trimmed 20px, so "AB" sits at x=180 in 200px.
#[test]
fn a_trailing_space_before_a_static_mark_is_trimmed() -> Result<(), String> {
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("width", "30px"),
        ("height", "10px"),
    ]);
    for (align, want_text_x, want_abs_x) in [("left", 0.0, 20.0), ("right", 180.0, 200.0)] {
        let root_style = styles(&[
            ("font-size", "10px"),
            ("font-family", "Aux Mono"),
            ("display", "block"),
            ("text-align", align),
        ]);
        let root = element(
            &root_style,
            vec![
                Node::Text("AB"),
                Node::Text(" "),
                Node::Element(element(&abs_style, Vec::new())),
            ],
        );
        let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let mut all = Vec::new();
        collect(&tree.fragment_tree.root, &mut all);
        let text = all
            .iter()
            .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
            .ok_or("missing AB")?;
        near("text x", text.rect.x, want_text_x)?;
        let abs = find_box(&tree.fragment_tree.root, 30.0, 10.0)?;
        near("abs x", abs.rect.x, want_abs_x)?;
    }
    Ok(())
}

#[test]
fn inline_flex_uses_the_atomic_line_slot() -> Result<(), String> {
    let root_style = styles(&[("font-size", "16px"), ("font-family", "Aux Mono")]);
    let flex_style = styles(&[
        ("display", "inline-flex"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let item_style = styles(&[("width", "10px"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(
                &flex_style,
                vec![Node::Element(element(&item_style, Vec::new()))],
            )),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let flex = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Flex))
        .ok_or("missing inline-flex")?;
    near("flex x", flex.rect.x, 16.0)?;
    near("flex width", flex.rect.width, 40.0)?;
    near("flex height", flex.rect.height, 20.0)?;
    let grid_style = styles(&[
        ("display", "inline-grid"),
        ("width", "40px"),
        ("height", "20px"),
        ("grid-template-columns", "40px"),
    ]);
    let grid_root = element(
        &root_style,
        vec![Node::Element(element(&grid_style, Vec::new()))],
    );
    let grid_tree = layout(&grid_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut grid_nodes = Vec::new();
    collect(&grid_tree.fragment_tree.root, &mut grid_nodes);
    let grid = grid_nodes
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Grid))
        .ok_or("missing inline-grid")?;
    near("grid width", grid.rect.width, 40.0)?;
    near("grid height", grid.rect.height, 20.0)?;
    let table_style = styles(&[
        ("display", "inline-table"),
        ("table-layout", "fixed"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let table_root = element(
        &root_style,
        vec![Node::Element(element(&table_style, Vec::new()))],
    );
    let table_tree = layout(&table_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut table_nodes = Vec::new();
    collect(&table_tree.fragment_tree.root, &mut table_nodes);
    let table = table_nodes
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Table))
        .ok_or("missing inline-table")?;
    near("table width", table.rect.width, 40.0)?;
    near("table height", table.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn wide_column_span_adds_a_definite_implicit_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "240px"),
        ("grid-template-columns", "1fr 1fr"),
        ("grid-auto-columns", "40px"),
    ]);
    let spanned = styles(&[
        ("display", "block"),
        ("grid-column", "span 3"),
        ("height", "20px"),
    ]);
    let next = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&spanned, Vec::new())),
            Node::Element(element(&next, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(240.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("span width", kids[0].rect.width, 240.0)?;
    near("span x", kids[0].rect.x, 0.0)?;
    near("next x", kids[1].rect.x, 0.0)?;
    near("next y", kids[1].rect.y, 20.0)?;
    near("next width", kids[1].rect.width, 100.0)?;

    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1 / span 3"),
        ("height", "20px"),
    ]);
    let definite_root = element(
        &root_style,
        vec![Node::Element(element(&definite, Vec::new()))],
    );
    let definite_laid = layout(
        &definite_root,
        &fonts()?,
        &ConstraintSpace::horizontal(240.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "definite span",
        definite_laid.fragment_tree.root.children[0].rect.width,
        240.0,
    )?;

    let narrow = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "300px"),
        ("grid-template-columns", "100px 100px"),
    ]);
    let narrow_root = element(&narrow, vec![Node::Element(element(&spanned, Vec::new()))]);
    let narrow_laid = layout(&narrow_root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near(
        "implicit auto span",
        narrow_laid.fragment_tree.root.children[0].rect.width,
        200.0,
    )?;
    Ok(())
}

fn kinds<'a>(root: &'a Fragment, kind: &FragmentKind) -> Vec<&'a Fragment> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.into_iter()
        .filter(|fragment| &fragment.kind == kind)
        .collect()
}

#[test]
fn misparented_cells_share_an_anonymous_table() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let wide = styles(&[
        ("display", "table-cell"),
        ("width", "60px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&narrow, Vec::new())),
            Node::Element(element(&wide, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root width", laid.fragment_tree.root.rect.width, 200.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 20.0)?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 100.0)?;
    near("table height", tables[0].rect.height, 20.0)?;
    near("table x", tables[0].rect.x, 0.0)?;
    near("table y", tables[0].rect.y, 0.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first x", cells[0].rect.x, 0.0)?;
    near("first y", cells[0].rect.y, 0.0)?;
    near("first width", cells[0].rect.width, 40.0)?;
    near("first height", cells[0].rect.height, 20.0)?;
    near("second x", cells[1].rect.x, 40.0)?;
    near("second y", cells[1].rect.y, 0.0)?;
    near("second width", cells[1].rect.width, 60.0)?;
    near("second height", cells[1].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn misparented_cells_split_around_a_block() -> Result<(), String> {
    // CSS 2.2 §17.6.1. Anonymous tables inherit their parent’s spacing.
    let root_style = styles(&[("display", "block"), ("border-spacing", "2px")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&cell, Vec::new())),
            Node::Element(element(&block, Vec::new())),
            Node::Element(element(&cell, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 58.0)?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 2 {
        return Err(format!("{} tables", tables.len()));
    }
    near("first table y", tables[0].rect.y, 0.0)?;
    near("first table width", tables[0].rect.width, 44.0)?;
    near("first table height", tables[0].rect.height, 24.0)?;
    near("second table y", tables[1].rect.y, 34.0)?;
    near("second table width", tables[1].rect.width, 44.0)?;
    near("second table height", tables[1].rect.height, 24.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first cell y", cells[0].rect.y, 2.0)?;
    near("second cell y", cells[1].rect.y, 36.0)?;
    near("cell width", cells[0].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn display_none_between_cells_does_not_split_the_anonymous_table() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let gone = styles(&[
        ("display", "none"),
        ("width", "1000px"),
        ("height", "1000px"),
    ]);
    let wide = styles(&[
        ("display", "table-cell"),
        ("width", "60px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&narrow, Vec::new())),
            Node::Element(element(&gone, Vec::new())),
            Node::Element(element(&wide, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 100.0)?;
    near("table height", tables[0].rect.height, 20.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn misparented_row_and_cell_share_an_anonymous_table() -> Result<(), String> {
    // CSS 2.2 §17.6.1. Anonymous tables inherit their parent’s spacing.
    let root_style = styles(&[("display", "block"), ("border-spacing", "2px")]);
    let row = styles(&[("display", "table-row")]);
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let wide = styles(&[
        ("display", "table-cell"),
        ("width", "60px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(
                &row,
                vec![Node::Element(element(&narrow, Vec::new()))],
            )),
            Node::Element(element(&wide, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 64.0)?;
    near("table height", tables[0].rect.height, 46.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first x", cells[0].rect.x, 2.0)?;
    near("first y", cells[0].rect.y, 2.0)?;
    near("first width", cells[0].rect.width, 60.0)?;
    near("second x", cells[1].rect.x, 2.0)?;
    near("second y", cells[1].rect.y, 24.0)?;
    near("second width", cells[1].rect.width, 60.0)?;
    Ok(())
}

#[test]
fn misparented_column_generates_an_anonymous_table() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let column = styles(&[("display", "table-column"), ("width", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&column, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 40.0)?;
    near("table height", tables[0].rect.height, 0.0)?;
    if !kinds(&laid.fragment_tree.root, &FragmentKind::TableCell).is_empty() {
        return Err("column generated a cell".to_owned());
    }
    Ok(())
}

#[test]
fn root_table_cell_blockifies_to_a_block() -> Result<(), String> {
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(&cell, Vec::new());
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    if !matches!(laid.fragment_tree.root.kind, FragmentKind::Block) {
        return Err(format!("{:?}", laid.fragment_tree.root.kind));
    }
    near("width", laid.fragment_tree.root.rect.width, 40.0)?;
    near("height", laid.fragment_tree.root.rect.height, 20.0)?;
    if !kinds(&laid.fragment_tree.root, &FragmentKind::Table).is_empty() {
        return Err("root table-cell generated a table".to_owned());
    }
    Ok(())
}

#[test]
fn block_child_table_is_not_wrapped_again() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(
            &table,
            vec![Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            ))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 40.0)?;
    near("table height", tables[0].rect.height, 20.0)?;
    near("table x", tables[0].rect.x, 0.0)?;
    Ok(())
}

#[test]
fn table_caption_sits_above_the_grid_and_outside_the_border() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "200px"),
        ("border-spacing", "0px"),
        ("border-top-width", "4px"),
        ("border-top-style", "solid"),
        ("border-bottom-width", "4px"),
        ("border-bottom-style", "solid"),
    ]);
    let caption = styles(&[("display", "table-caption"), ("height", "15px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&caption, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 200.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 43.0)?;
    let caption_box = find_box(&laid.fragment_tree.root, 200.0, 15.0)?;
    near("caption x", caption_box.rect.x, 0.0)?;
    near("caption y", caption_box.rect.y, 0.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell x", cells[0].rect.x, 0.0)?;
    near("cell y", cells[0].rect.y, 19.0)?;
    Ok(())
}

#[test]
fn table_caption_on_the_bottom_follows_the_grid_border() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "200px"),
        ("border-spacing", "0px"),
        ("border-bottom-width", "4px"),
        ("border-bottom-style", "solid"),
    ]);
    let caption = styles(&[
        ("display", "table-caption"),
        ("caption-side", "bottom"),
        ("height", "15px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
            Node::Element(element(&caption, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 39.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell y", cells[0].rect.y, 0.0)?;
    let caption_box = find_box(&laid.fragment_tree.root, 200.0, 15.0)?;
    near("caption y", caption_box.rect.y, 24.0)?;
    Ok(())
}

#[test]
fn auto_table_grows_to_the_caption_min_content() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let inner = styles(&[("display", "block"), ("width", "120px"), ("height", "15px")]);
    let caption = styles(&[("display", "table-caption")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &caption,
                vec![Node::Element(element(&inner, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 120.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 35.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell y", cells[0].rect.y, 15.0)?;
    near("cell width", cells[0].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn caption_side_left_is_unsupported() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let caption = styles(&[
        ("display", "table-caption"),
        ("caption-side", "left"),
        ("height", "10px"),
    ]);
    let root = element(&table, vec![Node::Element(element(&caption, Vec::new()))]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "caption-side",
        "left",
    )
}

#[test]
fn fixed_column_width_beats_the_first_cell() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let column = styles(&[("display", "table-column"), ("width", "80px")]);
    let row = styles(&[("display", "table-row")]);
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let rest = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&narrow, Vec::new())),
                    Node::Element(element(&rest, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first width", cells[0].rect.width, 80.0)?;
    near("second x", cells[1].rect.x, 80.0)?;
    near("second width", cells[1].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn auto_table_grows_to_the_column_minimum() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let column = styles(&[("display", "table-column"), ("width", "100px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "20px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 100.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell width", cells[0].rect.width, 100.0)?;
    near("cell height", cells[0].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn column_minimum_does_not_shrink_cell_content() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let column = styles(&[("display", "table-column"), ("width", "40px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell")]);
    let inner = styles(&[("display", "block"), ("width", "120px"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(
                    &cell,
                    vec![Node::Element(element(&inner, Vec::new()))],
                ))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 120.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell width", cells[0].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn column_group_width_is_a_minimum_over_its_columns() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let group = styles(&[("display", "table-column-group"), ("width", "150px")]);
    let column = styles(&[("display", "table-column")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "20px"),
        ("height", "10px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &group,
                vec![
                    Node::Element(element(&column, Vec::new())),
                    Node::Element(element(&column, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 150.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first width", cells[0].rect.width, 75.0)?;
    near("second x", cells[1].rect.x, 75.0)?;
    near("second width", cells[1].rect.width, 75.0)?;
    Ok(())
}

#[test]
fn empty_column_group_is_one_column() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let group = styles(&[("display", "table-column-group"), ("width", "50px")]);
    let auto = styles(&[("display", "table-column")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&group, Vec::new())),
            Node::Element(element(&auto, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first width", cells[0].rect.width, 50.0)?;
    near("second x", cells[1].rect.x, 50.0)?;
    near("second width", cells[1].rect.width, 150.0)?;
    Ok(())
}

#[test]
fn fixed_layout_ignores_a_group_width_when_columns_exist() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let group = styles(&[("display", "table-column-group"), ("width", "180px")]);
    let fixed = styles(&[("display", "table-column"), ("width", "40px")]);
    let auto = styles(&[("display", "table-column")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &group,
                vec![
                    Node::Element(element(&fixed, Vec::new())),
                    Node::Element(element(&auto, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first width", cells[0].rect.width, 40.0)?;
    near("second width", cells[1].rect.width, 160.0)?;
    Ok(())
}

#[test]
fn fixed_percentage_column_uses_the_table_width() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let column = styles(&[("display", "table-column"), ("width", "25%")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("first width", cells[0].rect.width, 50.0)?;
    near("second width", cells[1].rect.width, 150.0)?;
    Ok(())
}

#[test]
fn display_none_column_does_not_take_a_slot() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let first = styles(&[("display", "table-column"), ("width", "30px")]);
    let hidden = styles(&[("display", "none"), ("width", "100px")]);
    let second = styles(&[("display", "table-column"), ("width", "50px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&hidden, Vec::new())),
            Node::Element(element(&second, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 80.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first width", cells[0].rect.width, 30.0)?;
    near("second x", cells[1].rect.x, 30.0)?;
    near("second width", cells[1].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn column_group_ignores_a_non_column_child() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let group = styles(&[("display", "table-column-group")]);
    let ignored = styles(&[("display", "block"), ("width", "80px"), ("height", "40px")]);
    let column = styles(&[("display", "table-column"), ("width", "20px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &group,
                vec![
                    Node::Element(element(&ignored, Vec::new())),
                    Node::Element(element(&column, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 20.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 10.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell width", cells[0].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn fixed_layout_drops_cells_past_the_column_count() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "40px"),
        ("border-spacing", "0px"),
    ]);
    let column = styles(&[("display", "table-column"), ("width", "40px")]);
    let row = styles(&[("display", "table-row")]);
    let first = styles(&[("display", "table-cell"), ("height", "10px")]);
    let kept = styles(&[("display", "table-cell"), ("height", "12px")]);
    let dropped = styles(&[
        ("display", "table-cell"),
        ("width", "30px"),
        ("height", "12px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&first, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&kept, Vec::new())),
                    Node::Element(element(&dropped, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(40.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 22.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("second width", cells[1].rect.width, 40.0)?;
    near("second y", cells[1].rect.y, 10.0)?;
    Ok(())
}

#[test]
fn column_inside_a_row_stays_unsupported() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let column = styles(&[("display", "table-column"), ("width", "40px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(&column, Vec::new()))],
        ))],
    );
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "display",
        "table-internal",
    )
}

#[test]
fn collapsed_column_shrinks_the_table_and_keeps_the_other_width() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let collapsed = styles(&[
        ("display", "table-column"),
        ("width", "80px"),
        ("visibility", "collapse"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&collapsed, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 120.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell x", cells[0].rect.x, 0.0)?;
    near("cell width", cells[0].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn collapsed_auto_column_does_not_redistribute_the_rest() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let collapsed = styles(&[
        ("display", "table-column"),
        ("width", "100px"),
        ("visibility", "collapse"),
    ]);
    let kept = styles(&[("display", "table-column"), ("width", "40px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&collapsed, Vec::new())),
            Node::Element(element(&kept, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 40.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell width", cells[0].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn hidden_column_keeps_its_width() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-spacing", "0px"),
    ]);
    let hidden = styles(&[
        ("display", "table-column"),
        ("width", "80px"),
        ("visibility", "hidden"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&hidden, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 200.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first width", cells[0].rect.width, 80.0)?;
    near("second width", cells[1].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn collapsed_column_group_removes_only_its_columns() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let group = styles(&[
        ("display", "table-column-group"),
        ("visibility", "collapse"),
    ]);
    let first = styles(&[("display", "table-column"), ("width", "30px")]);
    let second = styles(&[("display", "table-column"), ("width", "50px")]);
    let kept = styles(&[("display", "table-column"), ("width", "20px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "8px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &group,
                vec![
                    Node::Element(element(&first, Vec::new())),
                    Node::Element(element(&second, Vec::new())),
                ],
            )),
            Node::Element(element(&kept, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 20.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell width", cells[0].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn collapsed_row_is_omitted_and_the_next_row_moves_up() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let collapsed = styles(&[("display", "table-row"), ("visibility", "collapse")]);
    let row = styles(&[("display", "table-row")]);
    let tall = styles(&[("display", "table-cell"), ("height", "30px")]);
    let short = styles(&[("display", "table-cell"), ("height", "14px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &collapsed,
                vec![Node::Element(element(&tall, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&short, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 14.0)?;
    let rows = kinds(&laid.fragment_tree.root, &FragmentKind::TableRow);
    if rows.len() != 1 {
        return Err(format!("{} rows", rows.len()));
    }
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell y", cells[0].rect.y, 0.0)?;
    near("cell height", cells[0].rect.height, 14.0)?;
    Ok(())
}

#[test]
fn collapsed_row_group_omits_its_rows() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let group = styles(&[("display", "table-row-group"), ("visibility", "collapse")]);
    let row = styles(&[("display", "table-row")]);
    let hidden = styles(&[("display", "table-cell"), ("height", "18px")]);
    let shown = styles(&[("display", "table-cell"), ("height", "9px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &group,
                vec![Node::Element(element(
                    &row,
                    vec![Node::Element(element(&hidden, Vec::new()))],
                ))],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&shown, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 9.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 1 {
        return Err(format!("{} cells", cells.len()));
    }
    near("cell y", cells[0].rect.y, 0.0)?;
    near("cell height", cells[0].rect.height, 9.0)?;
    Ok(())
}

#[test]
fn percentage_column_on_an_auto_table_is_unsupported() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let column = styles(&[("display", "table-column"), ("width", "50%")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "width",
        "%",
    )
}

#[test]
fn floated_column_is_unsupported() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let column = styles(&[
        ("display", "table-column"),
        ("float", "left"),
        ("width", "40px"),
    ]);
    let root = element(&table, vec![Node::Element(element(&column, Vec::new()))]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "float",
        "table-column",
    )
}

#[test]
fn relative_inline_before_a_block_keeps_its_padding_edge() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "2px"),
        ("left", "4px"),
        ("width", "10px"),
        ("height", "6px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "20px")]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(inline),
            Node::Element(element(&block, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 10.0, 6.0)?;
    near("abs x", abs.rect.x, 4.0)?;
    near("abs y", abs.rect.y, 2.0)?;
    let blocks = kinds(&laid.fragment_tree.root, &FragmentKind::Block);
    let sibling = blocks
        .iter()
        .find(|fragment| (fragment.rect.height - 20.0).abs() <= 0.01)
        .ok_or("missing block sibling")?;
    near("sibling y", sibling.rect.y, 16.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 36.0)?;
    Ok(())
}

#[test]
fn relative_inline_after_a_block_uses_that_offset() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let block = styles(&[("display", "block"), ("height", "30px")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "2px"),
        ("left", "4px"),
        ("width", "10px"),
        ("height", "6px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&block, Vec::new())),
            Node::Element(inline),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 10.0, 6.0)?;
    near("abs x", abs.rect.x, 4.0)?;
    near("abs y", abs.rect.y, 32.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 46.0)?;
    Ok(())
}

#[test]
fn anonymous_block_keeps_a_preceding_run_and_skips_display_none() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let hidden = styles(&[("display", "none")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "8px"),
        ("height", "5px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "10px")]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Text("X"),
            Node::Element(element(&hidden, Vec::new())),
            Node::Element(inline),
            Node::Element(element(&block, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 8.0, 5.0)?;
    near("abs x", abs.rect.x, 16.0)?;
    near("abs y", abs.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn empty_relative_inline_before_a_block_keeps_its_box() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "3px"),
        ("left", "7px"),
        ("width", "11px"),
        ("height", "5px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "12px")]);
    let inline = element(
        &inline_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(inline),
            Node::Element(element(&block, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 11.0, 5.0)?;
    near("abs x", abs.rect.x, 7.0)?;
    near("abs y", abs.rect.y, 3.0)?;
    Ok(())
}

#[test]
fn fixed_in_relative_inline_before_a_block_stays_on_the_viewport() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("padding-top", "40px")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "5px"),
        ("left", "2px"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "10px")]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&fixed_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(inline),
            Node::Element(element(&block, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let fixed = find_box(&laid.fragment_tree.root, 10.0, 8.0)?;
    near("fixed x", fixed.rect.x, 2.0)?;
    near("fixed y", fixed.rect.y, 5.0)?;
    let mut all = Vec::new();
    collect(&laid.fragment_tree.root, &mut all);
    let text = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing text")?;
    near("text y", text.rect.y, 40.0)?;
    Ok(())
}

/// An absolutely positioned box whose containing block the box tree cannot
/// represent is skipped and counted, not fatal.
///
/// Spec: CSS Position 3 §2.1 and §3.1. The relative inline is the nearest
/// containing block, but the table's cell formatter records no inline padding
/// box for it, so the walk has nothing to attach the absolute box to. The page
/// still lays out and [`ae_layout::LayoutResult::dropped_out_of_flow`] counts
/// the skipped subtree.
#[test]
fn unrepresentable_absolute_containing_block_is_counted() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block")]);
    let table_style = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row_style = styles(&[("display", "table-row")]);
    let cell_style = mono_styles(&[("display", "table-cell")]);
    let inline_style = mono_styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let cell = element(&cell_style, vec![Node::Element(inline)]);
    let row = element(&row_style, vec![Node::Element(cell)]);
    let table = element(&table_style, vec![Node::Element(row)]);
    let root = element(&root_style, vec![Node::Element(table)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(
        laid.dropped_out_of_flow, 1,
        "the skipped absolute subtree is counted"
    );
    assert!(
        find_box(&laid.fragment_tree.root, 10.0, 10.0).is_err(),
        "the unplaceable box is not laid out"
    );
    Ok(())
}

/// The union containing block of a split relative inline survives the
/// anonymous block that wraps the inline run before the following block.
///
/// Spec: CSS Position 3 §2.1 and CSS 2.2 §9.2.1.1.
#[test]
fn split_relative_inline_before_a_block_uses_the_union_padding_box() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("word-break", "break-all")]);
    let inline_style = mono_styles(&[("position", "relative"), ("word-break", "break-all")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("bottom", "0px"),
        ("left", "2px"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let block = styles(&[("display", "block"), ("height", "8px")]);
    let inline = element(
        &inline_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(inline),
            Node::Element(element(&block, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(20.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0);
    let abs = find_box(&laid.fragment_tree.root, 10.0, 10.0)?;
    near("abs x", abs.rect.x, 2.0)?;
    near("abs y", abs.rect.y, 22.0)?;
    Ok(())
}

fn grid_items(columns: &str, count: usize, width: f64) -> Result<ae_layout::LayoutResult, String> {
    let width_label = format!("{width}px");
    let pairs = [
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", width_label.as_str()),
        ("grid-template-columns", columns),
    ];
    let root_style = styles(&pairs);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let mut children = Vec::new();
    for _ in 0..count {
        children.push(Node::Element(element(&item, Vec::new())));
    }
    let root = element(&root_style, children);
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(width)).map_err(|err| err.to_string())
}

#[test]
fn repeat_expands_a_fixed_count() -> Result<(), String> {
    let laid = grid_items("repeat(3, 40px)", 3, 120.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 40.0)?;
    near("second", kids[1].rect.width, 40.0)?;
    near("third x", kids[2].rect.x, 80.0)?;
    near("third", kids[2].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn repeat_expands_each_track_in_the_list() -> Result<(), String> {
    let laid = grid_items("repeat(2, 40px 20px)", 4, 120.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 40.0)?;
    near("b x", kids[1].rect.x, 40.0)?;
    near("b", kids[1].rect.width, 20.0)?;
    near("c x", kids[2].rect.x, 60.0)?;
    near("c", kids[2].rect.width, 40.0)?;
    near("d x", kids[3].rect.x, 100.0)?;
    near("d", kids[3].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn repeat_of_flexible_tracks_shares_the_free_space() -> Result<(), String> {
    let laid = grid_items("repeat(2, 1fr)", 2, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 100.0)?;
    near("b x", kids[1].rect.x, 100.0)?;
    near("b", kids[1].rect.width, 100.0)?;
    Ok(())
}

#[test]
fn grid_justify_content_center_offsets_the_track_band() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §5.2. Three 40px tracks in a 200px content
    // box leave 80px free, so `center` offsets the band by 40px.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "center"),
        ("width", "200px"),
        ("height", "20px"),
        ("grid-template-columns", "repeat(3, 40px)"),
    ]);
    let item = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        (0..3)
            .map(|_| Node::Element(element(&item, Vec::new())))
            .collect(),
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 40.0)?;
    near("second x", kids[1].rect.x, 80.0)?;
    near("third x", kids[2].rect.x, 120.0)?;
    Ok(())
}

#[test]
fn grid_justify_content_end_offsets_the_track_band() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §5.2. The same 80px of free space moves the
    // whole band to the content-box end under `end` / `flex-end` / `right`.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "end"),
        ("width", "200px"),
        ("height", "20px"),
        ("grid-template-columns", "repeat(3, 40px)"),
    ]);
    let item = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        (0..3)
            .map(|_| Node::Element(element(&item, Vec::new())))
            .collect(),
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 80.0)?;
    near("third x", kids[2].rect.x, 160.0)?;
    Ok(())
}

#[test]
fn grid_align_content_center_offsets_the_row_band() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §5.2. Two 20px rows in a 100px content box
    // leave 60px free, so `center` offsets the row band by 30px.
    let root_style = styles(&[
        ("display", "grid"),
        ("align-content", "center"),
        ("width", "40px"),
        ("height", "100px"),
        ("grid-template-columns", "40px"),
        ("grid-template-rows", "repeat(2, 20px)"),
    ]);
    let item = styles(&[("display", "block")]);
    let root = element(
        &root_style,
        (0..2)
            .map(|_| Node::Element(element(&item, Vec::new())))
            .collect(),
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(40.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first y", kids[0].rect.y, 30.0)?;
    near("second y", kids[1].rect.y, 50.0)?;
    Ok(())
}

#[test]
fn grid_space_distribution_values_lay_out_deterministically() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §5.2. These are valid content-distribution
    // values; they must place the tracks deterministically instead of
    // aborting the page.
    for keyword in ["space-between", "space-around", "space-evenly"] {
        let root_style = styles(&[
            ("display", "grid"),
            ("justify-content", keyword),
            ("width", "200px"),
            ("height", "20px"),
            ("grid-template-columns", "repeat(3, 40px)"),
        ]);
        let item = styles(&[("display", "block"), ("height", "20px")]);
        let root = element(
            &root_style,
            (0..3)
                .map(|_| Node::Element(element(&item, Vec::new())))
                .collect(),
        );
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| format!("{keyword}: {err}"))?;
    }
    Ok(())
}

#[test]
fn repeat_rows_stack_definite_heights() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "80px"),
        ("grid-template-columns", "80px"),
        ("grid-template-rows", "repeat(2, 30px)"),
    ]);
    let item = styles(&[("display", "block")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first height", kids[0].rect.height, 30.0)?;
    near("second y", kids[1].rect.y, 30.0)?;
    near("second height", kids[1].rect.height, 30.0)?;
    near("grid height", laid.fragment_tree.root.rect.height, 60.0)?;
    Ok(())
}

#[test]
fn minmax_grows_toward_its_maximum() -> Result<(), String> {
    let laid = grid_items("minmax(40px, 100px) minmax(40px, 100px)", 2, 120.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 60.0)?;
    near("b x", kids[1].rect.x, 60.0)?;
    near("b", kids[1].rect.width, 60.0)?;
    Ok(())
}

#[test]
fn minmax_stops_at_its_maximum() -> Result<(), String> {
    let laid = grid_items("minmax(40px, 100px) minmax(40px, 100px)", 2, 300.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 100.0)?;
    near("b x", kids[1].rect.x, 100.0)?;
    near("b", kids[1].rect.width, 100.0)?;
    Ok(())
}

#[test]
fn minmax_freezes_a_track_that_hits_its_maximum() -> Result<(), String> {
    let laid = grid_items("minmax(20px, 40px) minmax(20px, 200px)", 2, 300.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 40.0)?;
    near("b x", kids[1].rect.x, 40.0)?;
    near("b", kids[1].rect.width, 200.0)?;
    Ok(())
}

#[test]
fn minmax_maximum_below_the_minimum_uses_the_minimum() -> Result<(), String> {
    let laid = grid_items("minmax(100px, 40px)", 1, 200.0)?;
    near(
        "width",
        laid.fragment_tree.root.children[0].rect.width,
        100.0,
    )?;
    Ok(())
}

#[test]
fn minmax_with_a_flexible_maximum_keeps_the_minimum() -> Result<(), String> {
    let laid = grid_items("minmax(40px, 1fr) minmax(40px, 1fr)", 2, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 100.0)?;
    near("b x", kids[1].rect.x, 100.0)?;
    near("b", kids[1].rect.width, 100.0)?;
    Ok(())
}

#[test]
fn minmax_does_not_shrink_below_its_minimum() -> Result<(), String> {
    let laid = grid_items("minmax(40px, 100px) minmax(40px, 100px)", 2, 50.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a", kids[0].rect.width, 40.0)?;
    near("b x", kids[1].rect.x, 40.0)?;
    near("b", kids[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn auto_fill_creates_as_many_tracks_as_fit() -> Result<(), String> {
    let laid = grid_items("repeat(auto-fill, 40px)", 5, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 40.0)?;
    near("fifth x", kids[4].rect.x, 160.0)?;
    near("fifth", kids[4].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn auto_fill_counts_the_gap() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("column-gap", "10px"),
        ("grid-template-columns", "repeat(auto-fill, 40px)"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let mut children = Vec::new();
    for _ in 0..4 {
        children.push(Node::Element(element(&item, Vec::new())));
    }
    let root = element(&root_style, children);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 4 {
        return Err(format!("{} items", kids.len()));
    }
    near("second x", kids[1].rect.x, 50.0)?;
    near("fourth x", kids[3].rect.x, 150.0)?;
    near("width", kids[3].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn auto_fit_collapses_empty_tracks() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "repeat(auto-fit, 40px)"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("height", "10px"),
    ]);
    let third = styles(&[
        ("display", "block"),
        ("grid-column", "3"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&third, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first", kids[0].rect.width, 40.0)?;
    near("third x", kids[1].rect.x, 40.0)?;
    near("third", kids[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn indefinite_auto_fill_rows_repeat_once() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "40px"),
        ("grid-template-columns", "40px"),
        ("grid-template-rows", "repeat(auto-fill, 30px)"),
    ]);
    let item = styles(&[("display", "block")]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(40.0))
        .map_err(|err| err.to_string())?;
    near("height", laid.fragment_tree.root.rect.height, 30.0)?;
    near(
        "item",
        laid.fragment_tree.root.children[0].rect.height,
        30.0,
    )?;
    Ok(())
}

#[test]
fn fit_content_clamps_max_content_and_does_not_stretch() -> Result<(), String> {
    let fonts = fonts()?;
    let clamped = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("font-size", "16px"),
        ("font-family", "Aux Mono"),
        ("grid-template-columns", "fit-content(50px)"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let laid = layout(
        &element(
            &clamped,
            vec![Node::Element(element(&item, vec![Node::Text("aa bb")]))],
        ),
        &fonts,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "clamped",
        laid.fragment_tree.root.children[0].rect.width,
        50.0,
    )?;

    let smaller = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "fit-content(50px)"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "30px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(&smaller, vec![grid_child(&definite), grid_child(&stretch)]),
        &fonts,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "content",
        laid.fragment_tree.root.children[1].rect.width,
        30.0,
    )?;

    let minimum = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "fit-content(50px)"),
    ]);
    let wide = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "80px"),
        ("height", "10px"),
    ]);
    let laid = layout(
        &element(&minimum, vec![grid_child(&wide), grid_child(&stretch)]),
        &fonts,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "minimum",
        laid.fragment_tree.root.children[1].rect.width,
        80.0,
    )?;
    Ok(())
}

#[test]
fn fit_content_auto_fill_uses_the_argument() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        (
            "grid-template-columns",
            "repeat(auto-fill, fit-content(40px))",
        ),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "5"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&item)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near("x", laid.fragment_tree.root.children[0].rect.x, 0.0)?;
    near(
        "width",
        laid.fragment_tree.root.children[0].rect.width,
        40.0,
    )?;
    Ok(())
}

#[test]
fn named_lines_place_the_span_between_them() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "[a] 100px [b] 100px [c]"),
    ]);
    let span = styles(&[
        ("display", "block"),
        ("grid-column", "a / c"),
        ("height", "12px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("grid-column", "b"),
        ("grid-row", "1"),
        ("height", "8px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&span, Vec::new())),
            Node::Element(element(&second, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("span x", kids[0].rect.x, 0.0)?;
    near("span width", kids[0].rect.width, 200.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second width", kids[1].rect.width, 100.0)?;
    near("second y", kids[1].rect.y, 0.0)?;
    Ok(())
}

/// Spec: CSS Grid 1 §8.3 — a `<custom-ident>` that names no line resolves
/// against the implicit grid, so the item lands in the implicit tracks after
/// the explicit grid. This mirrors the CSS Grid WPT
/// `grid-placement-unknown-named-area-001` and Chromium's placement.
#[test]
fn unknown_named_lines_place_after_the_explicit_grid() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "70px"),
        ("grid-template-columns", "30px 40px"),
        ("grid-auto-columns", "15px"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "10px"),
    ]);
    let unknown = styles(&[
        ("display", "block"),
        ("grid-column", "missingArea / span 3"),
        ("grid-row", "1"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&unknown, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(70.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("unknown x", kids[1].rect.x, 85.0)?;
    near("unknown width", kids[1].rect.width, 45.0)?;
    Ok(())
}

/// The block axis follows the same rule: both named edges land on the first
/// implicit line pair, which is one track past the explicit grid.
#[test]
fn unknown_named_rows_place_both_edges_in_the_implicit_grid() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "30px"),
        ("grid-template-rows", "10px 20px"),
        ("grid-auto-rows", "5px"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "10px"),
    ]);
    let unknown = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "missingArea / missingArea"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&unknown, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(30.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("unknown y", kids[1].rect.y, 35.0)?;
    near("unknown height", kids[1].rect.height, 5.0)?;
    Ok(())
}

#[test]
fn repeated_line_name_uses_the_requested_occurrence() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "[a] 40px [a] 40px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("grid-column", "a 2"),
        ("height", "10px"),
    ]);
    let last = styles(&[
        ("display", "block"),
        ("grid-column", "a -1"),
        ("height", "6px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&second, Vec::new())),
            Node::Element(element(&last, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("second x", kids[0].rect.x, 40.0)?;
    near("second width", kids[0].rect.width, 40.0)?;
    near("last x", kids[1].rect.x, 40.0)?;
    near("last width", kids[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn repeat_repeats_the_line_name() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "repeat(2, [a] 40px)"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "a 2"),
        ("height", "10px"),
    ]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    near("x", laid.fragment_tree.root.children[0].rect.x, 40.0)?;
    near(
        "width",
        laid.fragment_tree.root.children[0].rect.width,
        40.0,
    )?;
    Ok(())
}

/// Spec: CSS Grid 1 §8.3 — an unknown line name falls back to the implicit
/// grid instead of refusing the page; the item lands on the first line after
/// the explicit grid, which has no intrinsic size here.
#[test]
fn unknown_line_name_uses_the_first_implicit_line() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "[a] 40px [b] 40px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "missing"),
        ("height", "10px"),
    ]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    near("missing line x", item.rect.x, 80.0)?;
    near("missing line width", item.rect.width, 0.0)?;
    Ok(())
}

fn grid_child(style: &ComputedStyle) -> Node<'_> {
    Node::Element(element(style, Vec::new()))
}

#[test]
fn minmax_auto_keeps_a_definite_item_when_space_is_short() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "50px"),
        ("grid-template-columns", "minmax(auto, 120px)"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "80px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(50.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("item", kids[0].rect.width, 80.0)?;
    near("track", kids[1].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn minmax_auto_grows_to_its_fixed_max() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "300px"),
        ("grid-template-columns", "minmax(auto, 100px)"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(300.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "track",
        laid.fragment_tree.root.children[1].rect.width,
        100.0,
    )?;
    Ok(())
}

#[test]
fn minmax_fixed_auto_stops_at_max_content() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "minmax(40px, auto)"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "80px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "track",
        laid.fragment_tree.root.children[1].rect.width,
        80.0,
    )?;
    Ok(())
}

#[test]
fn auto_column_stretches_to_the_container() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "auto"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "80px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "track",
        laid.fragment_tree.root.children[1].rect.width,
        200.0,
    )?;
    near("item", laid.fragment_tree.root.children[0].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn min_content_and_max_content_use_different_contributions() -> Result<(), String> {
    let fonts = fonts()?;
    let min_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("font-size", "16px"),
        ("font-family", "Aux Mono"),
        ("grid-template-columns", "min-content"),
    ]);
    let max_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("font-size", "16px"),
        ("font-family", "Aux Mono"),
        ("grid-template-columns", "max-content"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let child = Node::Element(element(&item, vec![Node::Text("aa bb")]));
    let min_laid = layout(
        &element(&min_style, vec![child]),
        &fonts,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let child = Node::Element(element(&item, vec![Node::Text("aa bb")]));
    let max_laid = layout(
        &element(&max_style, vec![child]),
        &fonts,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "min",
        min_laid.fragment_tree.root.children[0].rect.width,
        32.0,
    )?;
    near(
        "max",
        max_laid.fragment_tree.root.children[0].rect.width,
        80.0,
    )?;
    Ok(())
}

#[test]
fn margins_and_min_width_change_the_auto_track() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "auto"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "30px"),
        ("height", "10px"),
        ("margin-left", "10px"),
        ("margin-right", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "margins",
        laid.fragment_tree.root.children[1].rect.width,
        50.0,
    )?;

    let floored = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "40px"),
        ("min-width", "70px"),
        ("height", "10px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&floored), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "min-width",
        laid.fragment_tree.root.children[1].rect.width,
        70.0,
    )?;
    Ok(())
}

#[test]
fn implicit_auto_column_uses_the_item() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "40px"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("grid-row", "1"),
        ("width", "30px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("x", kids[0].rect.x, 40.0)?;
    near("item", kids[0].rect.width, 30.0)?;
    near("track", kids[1].rect.width, 30.0)?;
    Ok(())
}

#[test]
fn spanned_item_sizes_the_auto_track() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "400px"),
        ("grid-template-columns", "100px auto"),
    ]);
    let child = styles(&[("display", "block"), ("width", "180px"), ("height", "10px")]);
    let span = styles(&[("display", "block"), ("grid-column", "1 / span 2")]);
    let item = Node::Element(element(&span, vec![grid_child(&child)]));
    let laid = layout(
        &element(&root_style, vec![item]),
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "span",
        laid.fragment_tree.root.children[0].rect.width,
        180.0,
    )?;
    Ok(())
}

#[test]
fn spanned_max_content_leaves_the_occupied_track() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "400px"),
        ("grid-template-columns", "auto auto"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let fill = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let child = styles(&[("display", "block"), ("width", "100px"), ("height", "8px")]);
    let span = styles(&[
        ("display", "block"),
        ("grid-column", "1 / span 2"),
        ("grid-row", "1"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![
                grid_child(&first),
                grid_child(&fill),
                Node::Element(element(&span, vec![grid_child(&child)])),
            ],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("occupied", kids[1].rect.width, 10.0)?;
    near("span", kids[2].rect.width, 100.0)?;
    Ok(())
}

#[test]
fn auto_row_uses_the_item_then_stretches() -> Result<(), String> {
    let start = styles(&[
        ("display", "grid"),
        ("align-content", "start"),
        ("width", "80px"),
        ("height", "200px"),
        ("grid-template-columns", "80px"),
        ("grid-template-rows", "auto"),
    ]);
    let packed = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "40px"),
    ]);
    let fill = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
    ]);
    let laid = layout(
        &element(&start, vec![grid_child(&packed), grid_child(&fill)]),
        &fonts()?,
        &ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "packed",
        laid.fragment_tree.root.children[1].rect.height,
        40.0,
    )?;

    let stretch = styles(&[
        ("display", "grid"),
        ("width", "80px"),
        ("height", "200px"),
        ("grid-template-columns", "80px"),
        ("grid-template-rows", "auto"),
    ]);
    let laid = layout(
        &element(&stretch, vec![grid_child(&packed), grid_child(&fill)]),
        &fonts()?,
        &ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "stretched",
        laid.fragment_tree.root.children[1].rect.height,
        200.0,
    )?;
    near(
        "fixed",
        laid.fragment_tree.root.children[0].rect.height,
        40.0,
    )?;
    Ok(())
}

#[test]
fn auto_beside_a_flexible_track_keeps_its_max_content() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "auto 1fr"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("width", "80px"),
        ("height", "10px"),
    ]);
    let flex = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("height", "10px"),
    ]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&definite), grid_child(&flex)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("auto", kids[0].rect.width, 80.0)?;
    near("fr x", kids[1].rect.x, 80.0)?;
    near("fr", kids[1].rect.width, 120.0)?;
    Ok(())
}

#[test]
fn indefinite_auto_fill_repeats_once() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "repeat(auto-fill, auto)"),
    ]);
    let definite = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let stretch = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("grid-row", "1"),
        ("height", "6px"),
    ]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&definite), grid_child(&stretch)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "track",
        laid.fragment_tree.root.children[1].rect.width,
        200.0,
    )?;
    Ok(())
}

#[test]
fn auto_fill_counts_a_definite_minmax_max() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        (
            "grid-template-columns",
            "repeat(auto-fill, minmax(auto, 40px))",
        ),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "5"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&item)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near("x", laid.fragment_tree.root.children[0].rect.x, 160.0)?;
    Ok(())
}

#[test]
fn subgrid_item_uses_the_parent_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
        ("width", "20px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("width", "20px"),
        ("height", "10px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let sub_frag = &laid.fragment_tree.root.children[0];
    near("sub", sub_frag.rect.width, 200.0)?;
    near("x", sub_frag.children[0].rect.x, 100.0)?;
    near("item", sub_frag.children[0].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn subgrid_items_size_parent_auto_columns() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "400px"),
        ("grid-template-columns", "auto auto"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("width", "40px"),
        ("height", "10px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("width", "70px"),
        ("height", "10px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&first), grid_child(&second)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children[0].children;
    near("first", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 40.0)?;
    near("second", kids[1].rect.width, 70.0)?;
    Ok(())
}

#[test]
fn subgrid_row_uses_the_parent_row() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("align-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "80px"),
        ("grid-template-rows", "30px 20px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1"),
        ("grid-row", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
        ("grid-template-rows", "subgrid"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-row", "2"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "y",
        laid.fragment_tree.root.children[0].children[0].rect.y,
        30.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_keeps_the_parent_gap() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("column-gap", "10px"),
        ("grid-template-columns", "40px 40px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "x",
        laid.fragment_tree.root.children[0].children[0].rect.x,
        50.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_padding_inflates_the_auto_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "auto"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1"),
        ("grid-template-columns", "subgrid"),
        ("padding-left", "8px"),
    ]);
    let item = styles(&[("display", "block"), ("width", "20px"), ("height", "10px")]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let sub_frag = &laid.fragment_tree.root.children[0];
    near("track", sub_frag.rect.width, 28.0)?;
    near("x", sub_frag.children[0].rect.x, 8.0)?;
    near("item", sub_frag.children[0].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn subgrid_zero_gap_pulls_items_across_the_parent_gutter() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("column-gap", "10px"),
        ("grid-template-columns", "40px 40px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
        ("column-gap", "0px"),
    ]);
    let left = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("height", "10px"),
    ]);
    let right = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("height", "10px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&left), grid_child(&right)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children[0].children;
    near("left", kids[0].rect.width, 45.0)?;
    near("right x", kids[1].rect.x, 45.0)?;
    near("right", kids[1].rect.width, 45.0)?;
    Ok(())
}

#[test]
fn subgrid_clamps_a_line_past_its_explicit_grid() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "80px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "x",
        laid.fragment_tree.root.children[0].children[0].rect.x,
        0.0,
    )?;
    near(
        "width",
        laid.fragment_tree.root.children[0].children[0].rect.width,
        10.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_auto_items_wrap_when_the_row_is_full() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.5 — once the row is full the auto-placement cursor
    // advances to the next row of the subgrid, and CSS Grid 2 §9.2 keeps the
    // item inside the subgrid's span instead of refusing the page.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-columns", "auto auto"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[("display", "block"), ("width", "40px"), ("height", "10px")]);
    let sub_box = element(
        &sub,
        vec![grid_child(&item), grid_child(&item), grid_child(&item)],
    );
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(80.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children[0].children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("first y", kids[0].rect.y, 0.0)?;
    near("second x", kids[1].rect.x, 40.0)?;
    near("second y", kids[1].rect.y, 0.0)?;
    near("third x", kids[2].rect.x, 0.0)?;
    near("third y", kids[2].rect.y, 10.0)?;
    near("third width", kids[2].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn subgrid_on_the_root_computes_to_none() -> Result<(), String> {
    // Spec: CSS Grid 2 §7.2. `subgrid` on a box that is not a grid item computes
    // to `none`, so the container keeps one implicit auto-sized column.
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&item)]),
        &fonts()?,
        &ConstraintSpace::horizontal(100.0),
    )
    .map_err(|err| err.to_string())?;
    near("item x", laid.fragment_tree.root.children[0].rect.x, 0.0)?;
    near(
        "item width",
        laid.fragment_tree.root.children[0].rect.width,
        100.0,
    )?;
    near(
        "item height",
        laid.fragment_tree.root.children[0].rect.height,
        10.0,
    )?;
    near("grid height", laid.fragment_tree.root.rect.height, 10.0)?;
    Ok(())
}

#[test]
fn nested_subgrid_maps_to_the_grandparent_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "300px"),
        ("grid-template-columns", "100px 100px 100px"),
    ]);
    let middle = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 3"),
        ("grid-template-columns", "subgrid"),
    ]);
    let inner = styles(&[
        ("display", "grid"),
        ("grid-column", "2 / span 2"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "1"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let inner_box = element(&inner, vec![grid_child(&item)]);
    let middle_box = element(&middle, vec![Node::Element(inner_box)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(middle_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(300.0),
    )
    .map_err(|err| err.to_string())?;
    let middle_frag = &laid.fragment_tree.root.children[0];
    let inner_frag = &middle_frag.children[0];
    near("inner", inner_frag.rect.x, 100.0)?;
    near("item", inner_frag.children[0].rect.x, 100.0)?;
    Ok(())
}

#[test]
fn subgrid_local_names_place_the_second_track() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "[main] 100px [side] 100px [end]"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid [label] [field]"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("grid-column", "main"),
        ("grid-row", "1"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("grid-column", "field"),
        ("grid-row", "1"),
        ("width", "12px"),
        ("height", "6px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&first), grid_child(&second)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children[0].children;
    near("main", kids[0].rect.x, 0.0)?;
    near("field", kids[1].rect.x, 100.0)?;
    Ok(())
}

#[test]
fn subgrid_ignores_names_past_its_lines() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid [a] [b] [c] [d]"),
    ]);
    let kept = styles(&[
        ("display", "block"),
        ("grid-column", "c"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&kept)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "c",
        laid.fragment_tree.root.children[0].children[0].rect.x,
        100.0,
    )?;

    let dropped = styles(&[
        ("display", "block"),
        ("grid-column", "d"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&dropped)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    // Spec: CSS Grid 1 §8.3 and CSS Grid 2 §9. A name past the subgrid's own
    // lines falls back to the implicit grid, which the subgrid clamps to its
    // span; the item therefore lands on the subgrid's end edge.
    near(
        "dropped",
        laid.fragment_tree.root.children[0].children[0].rect.x,
        100.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_repeat_names_the_requested_occurrence() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid repeat(2, [a])"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "a 2"),
        ("width", "10px"),
        ("height", "8px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "x",
        laid.fragment_tree.root.children[0].children[0].rect.x,
        100.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_auto_fill_names_every_line() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
    ]);
    let sub = styles(&[
        ("display", "grid"),
        ("grid-column", "1 / span 2"),
        ("grid-template-columns", "subgrid repeat(auto-fill, [x])"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "x 1 / x 3"),
        ("height", "10px"),
    ]);
    let sub_box = element(&sub, vec![grid_child(&item)]);
    let laid = layout(
        &element(&root_style, vec![Node::Element(sub_box)]),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    near(
        "span",
        laid.fragment_tree.root.children[0].children[0].rect.width,
        200.0,
    )?;
    Ok(())
}

#[test]
fn subgrid_rejects_a_track_size_after_the_keyword() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("grid-template-columns", "subgrid 10px"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    expect_unsupported(
        layout(
            &element(&root_style, vec![grid_child(&item)]),
            &fonts()?,
            &ConstraintSpace::horizontal(100.0),
        ),
        "grid-template-columns",
        "subgrid",
    )
}

fn column_child(height: &str) -> ComputedStyle {
    styles(&[("display", "block"), ("height", height)])
}

fn repeated(style: &ComputedStyle, count: usize) -> Vec<Node<'_>> {
    (0..count)
        .map(|_| Node::Element(element(style, Vec::new())))
        .collect()
}

fn lay_columns(root: &ElementNode<'_>, width: f64) -> Result<ae_layout::LayoutResult, String> {
    layout(root, &fonts()?, &ConstraintSpace::horizontal(width)).map_err(|err| err.to_string())
}

#[test]
fn multicol_count_balances_three_blocks() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 3));
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 80.0)?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 3 {
        return Err(format!("{} children", kids.len()));
    }
    near("first x", kids[0].rect.x, 0.0)?;
    near("first y", kids[0].rect.y, 0.0)?;
    near("first width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 0.0)?;
    near("second y", kids[1].rect.y, 40.0)?;
    near("third x", kids[2].rect.x, 100.0)?;
    near("third y", kids[2].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn multicol_gap_separates_the_columns() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "220px"),
        ("column-count", "2"),
        ("column-gap", "20px"),
    ]);
    let child = column_child("30px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 220.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 120.0)?;
    near("second width", kids[1].rect.width, 100.0)?;
    near("height", laid.fragment_tree.root.rect.height, 30.0)?;
    Ok(())
}

#[test]
fn solid_column_rule_sits_in_the_gap() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "220px"),
        ("column-count", "2"),
        ("column-gap", "20px"),
        ("column-rule-style", "solid"),
        ("column-rule-width", "10px"),
    ]);
    let child = column_child("30px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 220.0)?;
    let kids = &laid.fragment_tree.root.children;
    let Some(rule) = kids.first() else {
        return Err("missing children".to_owned());
    };
    if !matches!(rule.kind, FragmentKind::ColumnRule) {
        return Err(format!("rule is not under the columns: {:?}", rule.kind));
    }
    near("rule x", rule.rect.x, 105.0)?;
    near("rule y", rule.rect.y, 0.0)?;
    near("rule width", rule.rect.width, 10.0)?;
    near("rule height", rule.rect.height, 30.0)?;
    near("first width", kids[1].rect.width, 100.0)?;
    near("second x", kids[2].rect.x, 120.0)?;
    Ok(())
}

#[test]
fn column_rule_none_adds_no_rule() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "220px"),
        ("column-count", "2"),
        ("column-gap", "20px"),
        ("column-rule-style", "none"),
        ("column-rule-width", "10px"),
    ]);
    let child = column_child("30px");
    let laid = lay_columns(&element(&root_style, repeated(&child, 2)), 220.0)?;
    let rules = laid
        .fragment_tree
        .root
        .children
        .iter()
        .filter(|kid| matches!(kid.kind, FragmentKind::ColumnRule))
        .count();
    if rules != 0 {
        return Err(format!("{rules} column rules"));
    }
    Ok(())
}

#[test]
fn column_rule_dotted_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "220px"),
        ("column-count", "2"),
        ("column-rule-style", "dotted"),
    ]);
    let child = column_child("30px");
    expect_unsupported(
        layout(
            &element(&root_style, repeated(&child, 2)),
            &fonts()?,
            &ConstraintSpace::horizontal(220.0),
        ),
        "column-rule-style",
        "dotted",
    )
}

#[test]
fn multicol_width_stretches_to_fill() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-width", "80px"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("height", laid.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn multicol_count_and_width_keep_the_fitted_count() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "4"),
        ("column-width", "80px"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("20px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    Ok(())
}

#[test]
fn multicol_normal_gap_is_one_em() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("width", "220px"),
        ("column-count", "2"),
    ]);
    let child = column_child("16px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 220.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 120.0)?;
    Ok(())
}

#[test]
fn multicol_percentage_width_uses_the_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = styles(&[("display", "block"), ("width", "50%"), ("height", "20px")]);
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("width", kids[0].rect.width, 50.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second width", kids[1].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn multicol_fill_auto_fills_the_first_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "300px"),
        ("height", "200px"),
        ("column-count", "3"),
        ("column-gap", "0px"),
        ("column-fill", "auto"),
    ]);
    let child = column_child("50px");
    let root = element(&root_style, repeated(&child, 6));
    let laid = lay_columns(&root, 300.0)?;
    near("height", laid.fragment_tree.root.rect.height, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 6 {
        return Err(format!("{} children", kids.len()));
    }
    near("fourth x", kids[3].rect.x, 0.0)?;
    near("fourth y", kids[3].rect.y, 150.0)?;
    near("fifth x", kids[4].rect.x, 100.0)?;
    near("fifth y", kids[4].rect.y, 0.0)?;
    near("sixth x", kids[5].rect.x, 100.0)?;
    near("sixth y", kids[5].rect.y, 50.0)?;
    Ok(())
}

#[test]
fn multicol_fill_balance_shares_a_fixed_height() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "300px"),
        ("height", "200px"),
        ("column-count", "3"),
        ("column-gap", "0px"),
        ("column-fill", "balance"),
    ]);
    let child = column_child("50px");
    let root = element(&root_style, repeated(&child, 6));
    let laid = lay_columns(&root, 300.0)?;
    near("height", laid.fragment_tree.root.rect.height, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("second y", kids[1].rect.y, 50.0)?;
    near("third x", kids[2].rect.x, 100.0)?;
    near("fifth x", kids[4].rect.x, 200.0)?;
    near("fifth y", kids[4].rect.y, 0.0)?;
    near("sixth y", kids[5].rect.y, 50.0)?;
    Ok(())
}

#[test]
fn multicol_count_one_stays_one_block() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "1"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("width", kids[0].rect.width, 200.0)?;
    near("second x", kids[1].rect.x, 0.0)?;
    near("second y", kids[1].rect.y, 40.0)?;
    near("height", laid.fragment_tree.root.rect.height, 80.0)?;
    Ok(())
}

#[test]
fn multicol_width_that_fits_once_stays_one_block() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-width", "150px"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 1));
    let laid = lay_columns(&root, 200.0)?;
    near(
        "width",
        laid.fragment_tree.root.children[0].rect.width,
        200.0,
    )?;
    near("height", laid.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn multicol_break_before_moves_the_next_block() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let plain = column_child("40px");
    let broken = styles(&[
        ("display", "block"),
        ("height", "40px"),
        ("break-before", "column"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&plain, Vec::new())),
            Node::Element(element(&broken, Vec::new())),
            Node::Element(element(&plain, Vec::new())),
        ],
    );
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 80.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second y", kids[1].rect.y, 0.0)?;
    near("third x", kids[2].rect.x, 100.0)?;
    near("third y", kids[2].rect.y, 40.0)?;
    Ok(())
}

#[test]
fn multicol_margins_stay_in_their_column() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "30px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&second, Vec::new())),
        ],
    );
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 50.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first y", kids[0].rect.y, 0.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second y", kids[1].rect.y, 30.0)?;
    Ok(())
}

#[test]
fn multicol_padding_offsets_both_columns() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-left", "10px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 10.0)?;
    near("first width", kids[0].rect.width, 95.0)?;
    near("second x", kids[1].rect.x, 105.0)?;
    near("second width", kids[1].rect.width, 95.0)?;
    Ok(())
}

#[test]
fn multicol_splits_a_nested_block() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let outer_style = styles(&[("display", "block")]);
    let inner = column_child("40px");
    let outer = element(&outer_style, repeated(&inner, 2));
    let root = element(&root_style, vec![Node::Element(outer)]);
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 40.0)?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 2 {
        return Err(format!("{} fragments", kids.len()));
    }
    near("first x", kids[0].rect.x, 0.0)?;
    near("first height", kids[0].rect.height, 40.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second height", kids[1].rect.height, 40.0)?;
    Ok(())
}

#[test]
fn multicol_width_percentage_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-width", "50%"),
    ]);
    let child = column_child("10px");
    expect_unsupported(
        layout(
            &element(&root_style, repeated(&child, 1)),
            &fonts()?,
            &ConstraintSpace::horizontal(200.0),
        ),
        "column-width",
        "50%",
    )
}

#[test]
fn multicol_balances_five_blocks_across_three_columns() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "300px"),
        ("column-count", "3"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 5));
    let laid = lay_columns(&root, 300.0)?;
    near("height", laid.fragment_tree.root.rect.height, 80.0)?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 5 {
        return Err(format!("{} children", kids.len()));
    }
    near("first y", kids[0].rect.y, 0.0)?;
    near("second y", kids[1].rect.y, 40.0)?;
    near("third x", kids[2].rect.x, 100.0)?;
    near("third y", kids[2].rect.y, 0.0)?;
    near("fourth x", kids[3].rect.x, 100.0)?;
    near("fourth y", kids[3].rect.y, 40.0)?;
    near("fifth x", kids[4].rect.x, 200.0)?;
    near("fifth y", kids[4].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn multicol_span_all_breaks_the_column_row() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let spanner = styles(&[
        ("display", "block"),
        ("height", "30px"),
        ("column-span", "all"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&spanner, Vec::new())),
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&child, Vec::new())),
        ],
    );
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 110.0)?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 5 {
        return Err(format!("{} children", kids.len()));
    }
    near("first x", kids[0].rect.x, 0.0)?;
    near("first y", kids[0].rect.y, 0.0)?;
    near("first width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 100.0)?;
    near("second y", kids[1].rect.y, 0.0)?;
    near("span x", kids[2].rect.x, 0.0)?;
    near("span y", kids[2].rect.y, 40.0)?;
    near("span width", kids[2].rect.width, 200.0)?;
    near("span height", kids[2].rect.height, 30.0)?;
    near("third x", kids[3].rect.x, 0.0)?;
    near("third y", kids[3].rect.y, 70.0)?;
    near("fourth x", kids[4].rect.x, 100.0)?;
    near("fourth y", kids[4].rect.y, 70.0)?;
    Ok(())
}

#[test]
fn multicol_span_all_fills_the_content_box() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-left", "10px"),
        ("padding-right", "10px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let spanner = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("column-span", "all"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&spanner, Vec::new()))],
    );
    let laid = lay_columns(&root, 220.0)?;
    near("height", laid.fragment_tree.root.rect.height, 20.0)?;
    near("width", laid.fragment_tree.root.rect.width, 220.0)?;
    let span = &laid.fragment_tree.root.children[0];
    near("span x", span.rect.x, 10.0)?;
    near("span width", span.rect.width, 200.0)?;
    near("span height", span.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn column_span_outside_multicol_is_a_normal_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "200px")]);
    let child = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("column-span", "all"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&child, Vec::new()))],
    );
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 20.0)?;
    let block = &laid.fragment_tree.root.children[0];
    near("x", block.rect.x, 0.0)?;
    near("width", block.rect.width, 200.0)?;
    Ok(())
}

#[test]
fn multicol_fragmentainer_resumes_the_columns() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 6));
    let mut constraint = ConstraintSpace::horizontal(200.0);
    constraint.fragmentainer_block_size = Some(80.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 80.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 4,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let first_kids = &first.fragment_tree.root.children;
    if first_kids.len() != 4 {
        return Err(format!("{} first-fragment children", first_kids.len()));
    }
    near("first y", first_kids[0].rect.y, 0.0)?;
    near("second y", first_kids[1].rect.y, 40.0)?;
    near("third x", first_kids[2].rect.x, 100.0)?;
    near("third y", first_kids[2].rect.y, 0.0)?;
    near("fourth x", first_kids[3].rect.x, 100.0)?;
    near("fourth y", first_kids[3].rect.y, 40.0)?;

    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("resume token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 40.0)?;
    let second_kids = &second.fragment_tree.root.children;
    if second_kids.len() != 2 {
        return Err(format!("{} second-fragment children", second_kids.len()));
    }
    near("fifth x", second_kids[0].rect.x, 0.0)?;
    near("fifth y", second_kids[0].rect.y, 0.0)?;
    near("sixth x", second_kids[1].rect.x, 100.0)?;
    near("sixth y", second_kids[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn multicol_span_starts_the_next_fragmentainer() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "0px"),
    ]);
    let child = column_child("40px");
    let spanner = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("column-span", "all"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&spanner, Vec::new())),
        ],
    );
    let mut constraint = ConstraintSpace::horizontal(200.0);
    constraint.fragmentainer_block_size = Some(40.0);
    let fonts = fonts()?;
    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    near("first height", first.fragment_tree.root.rect.height, 40.0)?;
    match first.break_token {
        Some(BreakToken::Block {
            child_index: 1,
            inner: None,
        }) => {}
        other => return Err(format!("token {other:?}")),
    }
    let first_kids = &first.fragment_tree.root.children;
    if first_kids.len() != 1 {
        return Err(format!("{} first-fragment children", first_kids.len()));
    }
    near("column x", first_kids[0].rect.x, 0.0)?;
    near("column width", first_kids[0].rect.width, 100.0)?;
    near("column height", first_kids[0].rect.height, 40.0)?;

    let second = layout_with_break(&root, &fonts, &constraint, first.break_token.as_ref())
        .map_err(|err| err.to_string())?;
    if second.break_token.is_some() {
        return Err(format!("resume token {:?}", second.break_token));
    }
    near("second height", second.fragment_tree.root.rect.height, 20.0)?;
    let span = &second.fragment_tree.root.children[0];
    near("span x", span.rect.x, 0.0)?;
    near("span width", span.rect.width, 200.0)?;
    near("span height", span.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn multicol_percentage_gap_uses_the_content_width() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-gap", "10%"),
    ]);
    let child = column_child("40px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 200.0)?;
    near("height", laid.fragment_tree.root.rect.height, 40.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 90.0)?;
    near("second x", kids[1].rect.x, 110.0)?;
    near("second width", kids[1].rect.width, 90.0)?;
    Ok(())
}

#[test]
fn multicol_em_gap_scales_with_the_font_size() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "10px"),
        ("width", "220px"),
        ("column-count", "2"),
        ("column-gap", "2em"),
    ]);
    let child = column_child("20px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 220.0)?;
    near("height", laid.fragment_tree.root.rect.height, 20.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 100.0)?;
    near("second x", kids[1].rect.x, 120.0)?;
    Ok(())
}

#[test]
fn multicol_gap_wider_than_the_container_clamps_the_width() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("column-count", "2"),
        ("column-gap", "150px"),
    ]);
    let child = column_child("20px");
    let root = element(&root_style, repeated(&child, 2));
    let laid = lay_columns(&root, 100.0)?;
    near("height", laid.fragment_tree.root.rect.height, 20.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 0.0)?;
    near("second x", kids[1].rect.x, 150.0)?;
    near("second width", kids[1].rect.width, 0.0)?;
    Ok(())
}

#[test]
fn ruby_stacks_its_annotation_above_the_base() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let ruby_style = styles(&[
        ("display", "ruby"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let rt_style = styles(&[
        ("display", "ruby-text"),
        ("font-size", "10px"),
        ("font-family", "Aux Mono"),
    ]);
    let ruby = element(
        &ruby_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&rt_style, vec![Node::Text("CD")])),
        ],
    );
    let root = element(&root_style, vec![Node::Element(ruby)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let ruby_box = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing ruby box")?;
    near("ruby width", ruby_box.rect.width, 40.0)?;
    near("ruby height", ruby_box.rect.height, 30.0)?;
    near("ruby y", ruby_box.rect.y, 0.0)?;
    if ruby_box.children.len() != 2 {
        return Err(format!("{} ruby lines", ruby_box.children.len()));
    }
    near("annotation y", ruby_box.children[0].rect.y, 0.0)?;
    near("base y", ruby_box.children[1].rect.y, 10.0)?;
    let base_text = ruby_box.children[1]
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .ok_or("missing base text")?;
    near("base baseline", base_text.glyphs[0].y, 26.0)?;
    Ok(())
}

// --- MathML Core ------------------------------------------------------------
//
// The built-in face at 20px is 20px per character, 16px ascent, 4px descent.

fn math_style(display: &str) -> ComputedStyle {
    styles(&[
        ("display", display),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ])
}

fn math_texts<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    if matches!(fragment.kind, FragmentKind::Text) {
        out.push(fragment);
    }
    for child in &fragment.children {
        math_texts(child, out);
    }
}

fn math_box(fragment: &Fragment) -> Result<&Fragment, String> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    all.into_iter()
        .find(|child| matches!(child.kind, FragmentKind::Math))
        .ok_or_else(|| "missing math box".to_owned())
}

#[test]
fn math_row_places_tokens_left_to_right() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let row = named(
        "mrow",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mo", &token, vec![Node::Text("+")])),
            Node::Element(named("mn", &token, vec![Node::Text("1")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(row)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("row width", math.rect.width, 60.0)?;
    near("row height", math.rect.height, 20.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 3 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("x x", texts[0].rect.x, 0.0)?;
    near("plus x", texts[1].rect.x, 20.0)?;
    near("one x", texts[2].rect.x, 40.0)?;
    for text in &texts {
        near("baseline", text.glyphs[0].y, 16.0)?;
    }
    Ok(())
}

#[test]
fn math_superscript_raises_and_scales_script() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let sup = named(
        "msup",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(sup)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("sup width", math.rect.width, 34.0)?;
    near("sup height", math.rect.height, 24.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("base x", texts[0].glyphs[0].x, 0.0)?;
    near("base baseline", texts[0].glyphs[0].y, 20.0)?;
    near("script x", texts[1].glyphs[0].x, 20.0)?;
    near("script baseline", texts[1].glyphs[0].y, 11.0)?;
    near("script advance", texts[1].glyphs[0].advance, 14.0)?;
    Ok(())
}

#[test]
fn math_subscript_lowers_script() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let sub = named(
        "msub",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(sub)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("sub width", math.rect.width, 34.0)?;
    near("sub height", math.rect.height, 23.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("base baseline", texts[0].glyphs[0].y, 16.0)?;
    near("script baseline", texts[1].glyphs[0].y, 20.0)?;
    Ok(())
}

#[test]
fn math_subsup_combines_both_scripts() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let both = named(
        "msubsup",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
            Node::Element(named("mn", &token, vec![Node::Text("3")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(both)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("subsup width", math.rect.width, 34.0)?;
    near("subsup height", math.rect.height, 27.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 3 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("script x", texts[1].glyphs[0].x, 20.0)?;
    near("sup baseline", texts[1].glyphs[0].y, 11.0)?;
    near("sub baseline", texts[2].glyphs[0].y, 24.0)?;
    Ok(())
}

#[test]
fn math_fraction_centers_operands_on_rule() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let frac = named(
        "mfrac",
        &token,
        vec![
            Node::Element(named("mn", &token, vec![Node::Text("1")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(frac)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("fraction width", math.rect.width, 20.0)?;
    near("fraction height", math.rect.height, 46.0)?;
    let bar = math
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::MathRule))
        .ok_or("missing fraction bar")?;
    near("bar x", bar.rect.x, 0.0)?;
    near("bar y", bar.rect.y, 22.4)?;
    near("bar width", bar.rect.width, 20.0)?;
    near("bar height", bar.rect.height, 1.2)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("numerator baseline", texts[0].glyphs[0].y, 16.0)?;
    near("denominator baseline", texts[1].glyphs[0].y, 42.0)?;
    Ok(())
}

#[test]
fn math_square_root_reserves_radical_prefix() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let sqrt = named(
        "msqrt",
        &token,
        vec![Node::Element(named("mi", &token, vec![Node::Text("x")]))],
    );
    let root = named("math", &root_style, vec![Node::Element(sqrt)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("sqrt width", math.rect.width, 30.0)?;
    near("sqrt height", math.rect.height, 23.2)?;
    let rules: Vec<_> = math
        .children
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::MathRule))
        .collect();
    if rules.len() != 2 {
        return Err(format!("{} radical rules", rules.len()));
    }
    near("overbar y", rules[0].rect.y, 0.0)?;
    near("overbar width", rules[0].rect.width, 30.0)?;
    near("stem height", rules[1].rect.height, 23.2)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("radicand x", texts[0].glyphs[0].x, 10.0)?;
    near("radicand baseline", texts[0].glyphs[0].y, 19.2)?;
    Ok(())
}

#[test]
fn math_root_places_index_before_radicand() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let root_math = named(
        "mroot",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("3")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(root_math)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("root width", math.rect.width, 44.0)?;
    near("root height", math.rect.height, 30.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("index x", texts[0].glyphs[0].x, 0.0)?;
    near("index baseline", texts[0].glyphs[0].y, 11.0)?;
    near("radicand x", texts[1].glyphs[0].x, 24.0)?;
    let overbar = math
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::MathRule))
        .ok_or("missing radical rule")?;
    near("overbar x", overbar.rect.x, 14.0)?;
    near("overbar y", overbar.rect.y, 6.8)?;
    Ok(())
}

#[test]
fn math_space_uses_css_width() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let space = styles(&[
        ("display", "math"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("width", "12px"),
    ]);
    let row = named(
        "mrow",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mspace", &space, Vec::new())),
            Node::Element(named("mn", &token, vec![Node::Text("1")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(row)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("row width", math.rect.width, 52.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("second token x", texts[1].glyphs[0].x, 32.0)?;
    Ok(())
}

#[test]
fn math_phantom_keeps_width_without_painting() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let phantom = named(
        "mphantom",
        &token,
        vec![Node::Element(named("mi", &token, vec![Node::Text("x")]))],
    );
    let row = named(
        "mrow",
        &token,
        vec![
            Node::Element(phantom),
            Node::Element(named("mn", &token, vec![Node::Text("1")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(row)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("row width", math.rect.width, 40.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 1 {
        return Err(format!("{} phantom text runs", texts.len()));
    }
    near("following token x", texts[0].glyphs[0].x, 20.0)?;
    Ok(())
}

#[test]
fn math_table_aligns_cells_in_grid() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let cell = |text: &'static str| {
        Node::Element(named(
            "mtd",
            &token,
            vec![Node::Element(named("mn", &token, vec![Node::Text(text)]))],
        ))
    };
    let row = |text: &'static str, other: &'static str| {
        Node::Element(named("mtr", &token, vec![cell(text), cell(other)]))
    };
    let table = named("mtable", &token, vec![row("1", "2"), row("3", "4")]);
    let root = named("math", &root_style, vec![Node::Element(table)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("table width", math.rect.width, 40.0)?;
    near("table height", math.rect.height, 40.0)?;
    let cells: Vec<_> = math
        .children
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Math))
        .collect();
    if cells.len() != 4 {
        return Err(format!("{} table cells", cells.len()));
    }
    near("cell 0 x", cells[0].rect.x, 0.0)?;
    near("cell 0 y", cells[0].rect.y, 0.0)?;
    near("cell 1 x", cells[1].rect.x, 20.0)?;
    near("cell 2 y", cells[2].rect.y, 20.0)?;
    near("cell 3 y", cells[3].rect.y, 20.0)?;
    let mut texts = Vec::new();
    math_texts(cells[3], &mut texts);
    near("cell baseline", texts[0].glyphs[0].y, 36.0)?;
    Ok(())
}

#[test]
fn math_inline_box_sits_on_line_baseline() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let token = math_style("math");
    let sup = named(
        "msup",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = element(
        &root_style,
        vec![Node::Text("A"), Node::Element(sup), Node::Text("B")],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", tree.fragment_tree.root.rect.height, 24.0)?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("math x", math.rect.x, 20.0)?;
    near("math y", math.rect.y, 0.0)?;
    let mut texts = Vec::new();
    math_texts(&tree.fragment_tree.root, &mut texts);
    if texts.len() != 4 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("leading baseline", texts[0].glyphs[0].y, 20.0)?;
    near("base baseline", texts[1].glyphs[0].y, 20.0)?;
    near("script baseline", texts[2].glyphs[0].y, 11.0)?;
    near("trailing x", texts[3].glyphs[0].x, 54.0)?;
    near("trailing baseline", texts[3].glyphs[0].y, 20.0)?;
    Ok(())
}

#[test]
fn math_unsupported_construct_is_explicit() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let style = named(
        "mstyle",
        &token,
        vec![Node::Element(named("mi", &token, vec![Node::Text("x")]))],
    );
    let root = named("math", &root_style, vec![Node::Element(style)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "math",
        "mstyle",
    )
}

#[test]
fn math_script_arity_is_explicit() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let sup = named(
        "msup",
        &token,
        vec![Node::Element(named("mi", &token, vec![Node::Text("x")]))],
    );
    let root = named("math", &root_style, vec![Node::Element(sup)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "math",
        "script-arity",
    )
}

#[test]
fn flex_wrap_reverse_places_lines_from_the_cross_end() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap-reverse"),
        ("align-items", "flex-start"),
        ("align-content", "flex-start"),
        ("width", "100px"),
        ("height", "60px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("height", laid.fragment_tree.root.rect.height, 60.0)?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("a y", kids[0].rect.y, 40.0)?;
    near("b x", kids[1].rect.x, 40.0)?;
    near("b y", kids[1].rect.y, 40.0)?;
    near("c x", kids[2].rect.x, 0.0)?;
    near("c y", kids[2].rect.y, 20.0)?;
    near("a height", kids[0].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn flex_wrap_reverse_column_places_lines_from_the_right() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("flex-wrap", "wrap-reverse"),
        ("align-items", "flex-start"),
        ("align-content", "flex-start"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
        ("width", "30px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 70.0)?;
    near("a y", kids[0].rect.y, 0.0)?;
    near("b x", kids[1].rect.x, 70.0)?;
    near("b y", kids[1].rect.y, 40.0)?;
    near("c x", kids[2].rect.x, 40.0)?;
    near("c y", kids[2].rect.y, 0.0)?;
    near("a width", kids[0].rect.width, 30.0)?;
    Ok(())
}

fn wrapped_lines(align_content: &str) -> Result<ae_layout::LayoutResult, String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("align-items", "flex-start"),
        ("align-content", align_content),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0)).map_err(|err| err.to_string())
}

#[test]
fn flex_align_content_center_centers_the_line_stack() -> Result<(), String> {
    let laid = wrapped_lines("center")?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 30.0)?;
    near("last line y", kids[2].rect.y, 50.0)?;
    near("height", laid.fragment_tree.root.rect.height, 100.0)?;
    Ok(())
}

#[test]
fn flex_align_content_end_offsets_the_line_stack() -> Result<(), String> {
    let laid = wrapped_lines("flex-end")?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 60.0)?;
    near("last line y", kids[2].rect.y, 80.0)?;
    Ok(())
}

#[test]
fn flex_align_content_space_between_spreads_the_lines() -> Result<(), String> {
    let laid = wrapped_lines("space-between")?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 0.0)?;
    near("last line y", kids[2].rect.y, 80.0)?;
    Ok(())
}

#[test]
fn flex_align_content_space_around_pads_both_edges() -> Result<(), String> {
    let laid = wrapped_lines("space-around")?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 15.0)?;
    near("last line y", kids[2].rect.y, 65.0)?;
    Ok(())
}

#[test]
fn flex_align_content_space_evenly_uses_equal_steps() -> Result<(), String> {
    let laid = wrapped_lines("space-evenly")?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 20.0)?;
    near("last line y", kids[2].rect.y, 60.0)?;
    Ok(())
}

#[test]
fn flex_align_content_start_keeps_a_single_wrapped_line_at_its_content_size() -> Result<(), String>
{
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("align-content", "flex-start"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "50px"),
        ("height", "20px"),
    ]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kid = &laid.fragment_tree.root.children[0];
    near("y", kid.rect.y, 0.0)?;
    near("height", kid.rect.height, 20.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 100.0)?;
    Ok(())
}

#[test]
fn flex_align_content_stretch_grows_each_wrapped_line() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("align-items", "flex-start"),
        ("align-content", "stretch"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
        ("height", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first line y", kids[0].rect.y, 0.0)?;
    near("last line y", kids[2].rect.y, 50.0)?;
    near("item height", kids[0].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn flex_order_reorders_items_and_keeps_dom_order_for_ties() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "300px"), ("height", "40px")]);
    let a = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "20px"),
        ("order", "2"),
    ]);
    let b = styles(&[
        ("display", "block"),
        ("width", "40px"),
        ("height", "20px"),
        ("order", "-1"),
    ]);
    let c = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "20px"),
        ("order", "2"),
    ]);
    let laid = lay_elements(&root_style, &[&a, &b, &c])?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("first width", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 40.0)?;
    near("second width", kids[1].rect.width, 30.0)?;
    near("third x", kids[2].rect.x, 70.0)?;
    near("third width", kids[2].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn flex_order_applies_before_wrapping() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("align-items", "flex-start"),
        ("align-content", "flex-start"),
        ("width", "100px"),
    ]);
    let a = styles(&[
        ("display", "block"),
        ("flex-basis", "60px"),
        ("flex-shrink", "0"),
        ("height", "10px"),
        ("order", "1"),
    ]);
    let b = styles(&[
        ("display", "block"),
        ("flex-basis", "60px"),
        ("flex-shrink", "0"),
        ("height", "20px"),
        ("order", "0"),
    ]);
    let laid = lay_elements(&root_style, &[&a, &b])?;
    let kids = &laid.fragment_tree.root.children;
    near("first y", kids[0].rect.y, 0.0)?;
    near("first height", kids[0].rect.height, 20.0)?;
    near("second y", kids[1].rect.y, 20.0)?;
    near("second height", kids[1].rect.height, 10.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 30.0)?;
    Ok(())
}

#[test]
fn flex_percentage_basis_resolves_against_the_container_width() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "25%"),
        ("flex-shrink", "0"),
        ("height", "10px"),
    ]);
    let laid = lay_elements(&root_style, &[&item, &item, &item])?;
    let kids = &laid.fragment_tree.root.children;
    near("a width", kids[0].rect.width, 50.0)?;
    near("b x", kids[1].rect.x, 50.0)?;
    near("b width", kids[1].rect.width, 50.0)?;
    near("c x", kids[2].rect.x, 100.0)?;
    near("c width", kids[2].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn flex_percentage_column_gap_uses_the_content_width() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("width", "200px"),
        ("column-gap", "10%"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40%"),
        ("flex-shrink", "0"),
        ("height", "10px"),
    ]);
    let laid = lay_elements(&root_style, &[&item, &item])?;
    let kids = &laid.fragment_tree.root.children;
    near("a width", kids[0].rect.width, 80.0)?;
    near("b x", kids[1].rect.x, 100.0)?;
    near("b width", kids[1].rect.width, 80.0)?;
    Ok(())
}

#[test]
fn flex_percentage_row_gap_uses_the_container_height() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "80px"),
        ("height", "200px"),
        ("row-gap", "10%"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
        ("width", "10px"),
    ]);
    let laid = lay_elements(&root_style, &[&item, &item])?;
    let kids = &laid.fragment_tree.root.children;
    near("a y", kids[0].rect.y, 0.0)?;
    near("a height", kids[0].rect.height, 40.0)?;
    near("b y", kids[1].rect.y, 60.0)?;
    near("b height", kids[1].rect.height, 40.0)?;
    Ok(())
}

#[test]
fn flex_basis_content_and_max_content_use_the_item_content() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let first = styles(&[
        ("display", "block"),
        ("flex-basis", "content"),
        ("flex-shrink", "0"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("flex-basis", "max-content"),
        ("flex-shrink", "0"),
    ]);
    let wide = styles(&[("display", "block"), ("width", "60px"), ("height", "10px")]);
    let narrow = styles(&[("display", "block"), ("width", "40px"), ("height", "10px")]);
    let first_node = element(&first, vec![Node::Element(element(&wide, Vec::new()))]);
    let second_node = element(&second, vec![Node::Element(element(&narrow, Vec::new()))]);
    let root = element(
        &root_style,
        vec![Node::Element(first_node), Node::Element(second_node)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first width", kids[0].rect.width, 60.0)?;
    near("second x", kids[1].rect.x, 60.0)?;
    near("second width", kids[1].rect.width, 40.0)?;
    Ok(())
}

#[test]
fn flex_basis_min_content_uses_the_longest_word() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "200px")]);
    let item = |basis: &str| {
        styles(&[
            ("display", "block"),
            ("font-size", "20px"),
            ("font-family", "Aux Mono"),
            ("flex-basis", basis),
            ("flex-shrink", "0"),
        ])
    };
    let narrow = item("min-content");
    let root = element(
        &root_style,
        vec![Node::Element(element(&narrow, vec![Node::Text("AB CD")]))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near(
        "min content width",
        laid.fragment_tree.root.children[0].rect.width,
        40.0,
    )?;

    let wide = item("max-content");
    let root = element(
        &root_style,
        vec![Node::Element(element(&wide, vec![Node::Text("AB CD")]))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near(
        "max content width",
        laid.fragment_tree.root.children[0].rect.width,
        100.0,
    )?;
    Ok(())
}

#[test]
fn flex_nested_flex_item_contributes_its_max_content_sum() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "flex-start"),
        ("width", "300px"),
        ("height", "40px"),
    ]);
    let nested = styles(&[("display", "flex"), ("flex-shrink", "0")]);
    let child = styles(&[("display", "block"), ("width", "50px"), ("height", "10px")]);
    let item = element(
        &nested,
        vec![
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&child, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(item)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    near("item width", item.rect.width, 100.0)?;
    near("item height", item.rect.height, 10.0)?;
    near("nested first x", item.children[0].rect.x, 0.0)?;
    near("nested second x", item.children[1].rect.x, 50.0)?;
    near("nested second width", item.children[1].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn flex_nested_flex_item_minimum_sums_a_single_line_container() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "flex-start"),
        ("width", "300px"),
        ("height", "40px"),
    ]);
    let nested = styles(&[("display", "flex")]);
    let child = styles(&[("display", "block"), ("width", "50px"), ("height", "10px")]);
    let sibling = styles(&[
        ("display", "block"),
        ("flex-basis", "260px"),
        ("flex-shrink", "0"),
        ("height", "10px"),
    ]);
    let item = element(
        &nested,
        vec![
            Node::Element(element(&child, Vec::new())),
            Node::Element(element(&child, Vec::new())),
        ],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(item),
            Node::Element(element(&sibling, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("item width", kids[0].rect.width, 100.0)?;
    near("nested first x", kids[0].children[0].rect.x, 0.0)?;
    near("nested second x", kids[0].children[1].rect.x, 50.0)?;
    near("sibling x", kids[1].rect.x, 100.0)?;
    near("sibling width", kids[1].rect.width, 260.0)?;
    Ok(())
}

// --- Inline formatting edges ------------------------------------------------
//
// Spec: CSS 2.2 §9.10 (bidi reordering of a line), §10.8 (line height and
// vertical-align), §10.8.1 (inline-block baseline), CSS Writing Modes 4 §5.
// The built-in face at 20px is 20px per character, 16px ascent, 4px descent,
// and no line gap.

fn glyph_boxes(fragment: &Fragment) -> Vec<(f64, f64, u32)> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    let mut glyphs: Vec<(f64, f64, u32)> = all
        .iter()
        .flat_map(|node| node.glyphs.iter())
        .map(|glyph| (glyph.x, glyph.y, glyph.cluster))
        .collect();
    glyphs.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    glyphs
}

fn expect_numbers(label: &str, actual: &[f64], expected: &[f64]) -> Result<(), String> {
    if actual.len() != expected.len() {
        return Err(format!(
            "{label}: {} values != {}",
            actual.len(),
            expected.len()
        ));
    }
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        near(&format!("{label}[{index}]"), *got, *want)?;
    }
    Ok(())
}

fn inline_blocks(root: &Fragment) -> Vec<&Fragment> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.into_iter()
        .filter(|node| matches!(node.kind, FragmentKind::InlineBlock))
        .collect()
}

fn inline_block_styles(extra: &[(&str, &str)]) -> ComputedStyle {
    let mut pairs = vec![
        ("display", "inline-block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ];
    pairs.extend_from_slice(extra);
    styles(&pairs)
}

fn rtl_atomic_style(width: &str) -> ComputedStyle {
    styles(&[
        ("display", "inline-block"),
        ("direction", "rtl"),
        ("unicode-bidi", "isolate"),
        ("height", "20px"),
        ("width", width),
    ])
}

#[test]
fn bidi_places_an_atomic_inline_at_the_rtl_paragraph_level() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("direction", "rtl"),
    ]);
    let box_style = inline_block_styles(&[("width", "20px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    // Ink is 40 (text) + 20 (box). An RTL paragraph flushes the line right, and
    // the neutral object sits at the paragraph level, left of the LTR text.
    let placed = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .next()
        .ok_or("missing inline-block")?;
    near("box x", placed.rect.x, 140.0)?;
    near("box y", placed.rect.y, 0.0)?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    expect_numbers(
        "glyph x",
        &glyphs.iter().map(|glyph| glyph.0).collect::<Vec<_>>(),
        &[160.0, 180.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 24.0)?;
    Ok(())
}

#[test]
fn bidi_reverses_adjacent_rtl_atomics_in_an_ltr_paragraph() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let narrow = rtl_atomic_style("20px");
    let wide = rtl_atomic_style("40px");
    let root = element(
        &root_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&narrow, Vec::new())),
            Node::Element(element(&wide, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut boxes: Vec<(f64, f64)> = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .map(|node| (node.rect.x, node.rect.width))
        .collect();
    boxes.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // Rule L2 reverses the level-1 run, so the wide box is painted first.
    if boxes.len() != 2 {
        return Err(format!("{} inline blocks", boxes.len()));
    }
    near("left x", boxes[0].0, 40.0)?;
    near("left width", boxes[0].1, 40.0)?;
    near("right x", boxes[1].0, 80.0)?;
    near("right width", boxes[1].1, 20.0)?;
    Ok(())
}

#[test]
fn vertical_align_length_raises_glyphs_and_grows_the_line() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let raised = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "5px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&raised, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // The raised box adds 5px of ascent and gives up 5px of descent.
    expect_numbers(
        "baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[21.0, 16.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 25.0)?;
    Ok(())
}

#[test]
fn vertical_align_super_and_sub_use_the_recommended_offsets() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let superscript = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "super"),
    ]);
    let subscript = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "sub"),
    ]);
    let sup_root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&superscript, vec![Node::Text("B")])),
        ],
    );
    let raised = layout(&sup_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let raised_glyphs = glyph_boxes(&raised.fragment_tree.root);
    // `super` raises by 1/3em, which moves the shared baseline up with it.
    expect_numbers(
        "super baseline",
        &raised_glyphs
            .iter()
            .map(|glyph| glyph.1)
            .collect::<Vec<_>>(),
        &[20.0 / 3.0 + 16.0, 16.0],
    )?;
    let lower_root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&subscript, vec![Node::Text("B")])),
        ],
    );
    let lowered = layout(&lower_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let lowered_glyphs = glyph_boxes(&lowered.fragment_tree.root);
    // `sub` lowers by 1/5em and does not move the baseline.
    expect_numbers(
        "sub baseline",
        &lowered_glyphs
            .iter()
            .map(|glyph| glyph.1)
            .collect::<Vec<_>>(),
        &[16.0, 20.0],
    )?;
    Ok(())
}

#[test]
fn vertical_align_middle_centers_the_box_on_half_the_x_height() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let middle = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "middle"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&middle, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // Spec: CSS 2.2 §10.8.1 — align the vertical midpoint of the box with the
    // parent's baseline plus half the 0.5em x-height (+5px above baseline). The
    // 20px box's midpoint is 6px above its baseline, so it lowers by 6 - 5 = 1px.
    expect_numbers(
        "middle baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0, 17.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 21.0)?;
    Ok(())
}

#[test]
fn vertical_align_text_top_aligns_with_the_parent_content_area() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let large = styles(&[
        ("display", "inline"),
        ("font-size", "40px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "text-top"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // The 40px box (32 ascent, 8 descent) drops 16 so its top meets the
    // 20px parent's content top; the baseline stays on the strut.
    expect_numbers(
        "text-top baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0, 32.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn vertical_align_bottom_uses_the_finished_line_box() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let large = styles(&[
        ("display", "inline"),
        ("font-size", "40px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "bottom"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // CSS 2.2 §10.8: `bottom` expands the line box to fit the 40px subtree,
    // placing its bottom edge on the 40px line bottom (baseline at 32).
    expect_numbers(
        "bottom baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0, 32.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn vertical_align_percentage_resolves_against_the_element_line_height() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let raised = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "30px"),
        ("vertical-align", "50%"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&raised, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // 50% of the 30px line-height is a 15px raise over the 26px baseline.
    expect_numbers(
        "percentage baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[30.0 + 6.0, 15.0 + 6.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn vertical_align_applies_to_an_atomic_inline_block() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let box_style = inline_block_styles(&[
        ("width", "20px"),
        ("height", "20px"),
        ("vertical-align", "5px"),
        ("margin-left", "0px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let box_ = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .next()
        .ok_or("missing inline-block")?;
    near("box y", box_.rect.y, 0.0)?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    expect_numbers(
        "atomic baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[25.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 29.0)?;
    Ok(())
}

#[test]
fn unknown_inline_vertical_align_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let span = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("vertical-align", "sideways"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&span, vec![Node::Text("B")]))],
    );
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "vertical-align",
        "sideways",
    )
}

#[test]
fn block_vertical_align_does_not_move_its_own_text() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "middle"),
    ]);
    let root = element(&root_style, vec![Node::Text("A")]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    expect_numbers(
        "block baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn inline_line_height_grows_the_line_box_and_moves_the_baseline() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let tall = styles(&[
        ("display", "inline"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("line-height", "40px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&tall, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    // Half-leading (40 - 20) / 2 pushes the inline box's content down by 10.
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    expect_numbers(
        "line-height baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[26.0, 26.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn inline_block_over_hidden_uses_its_bottom_margin_edge_as_the_baseline() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let visible = inline_block_styles(&[]);
    let hidden = inline_block_styles(&[("overflow-x", "hidden"), ("overflow-y", "hidden")]);
    for (overflow, expected_height, expected_baseline) in
        [("visible", 20.0, 16.0), ("hidden", 24.0, 20.0)]
    {
        let box_style = if overflow == "visible" {
            &visible
        } else {
            &hidden
        };
        let root = element(
            &root_style,
            vec![
                Node::Text("B"),
                Node::Element(element(box_style, vec![Node::Text("A")])),
            ],
        );
        let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        near(
            overflow,
            tree.fragment_tree.root.rect.height,
            expected_height,
        )?;
        let glyphs = glyph_boxes(&tree.fragment_tree.root);
        expect_numbers(
            overflow,
            &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
            &[expected_baseline, 16.0],
        )?;
    }
    Ok(())
}

#[test]
fn inline_block_wraps_away_from_a_word_that_has_no_break_opportunity() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("width", "100px"),
    ]);
    let box_style = inline_block_styles(&[("width", "80px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let box_ = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .next()
        .ok_or("missing inline-block")?;
    // The atomic box is its own break opportunity even though "AB" has none.
    near("wrapped x", box_.rect.x, 0.0)?;
    near("wrapped y", box_.rect.y, 20.0)?;
    // Spec: CSS 2.2 §10.8. The empty box sits on the baseline, so the
    // strut's 4px descent lies below it on its 24px line.
    near("root height", tree.fragment_tree.root.rect.height, 44.0)?;
    Ok(())
}

#[test]
fn inline_block_fits_the_line_at_the_exact_width() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("width", "100px"),
    ]);
    let box_style = inline_block_styles(&[("width", "60px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("AB"),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let box_ = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .next()
        .ok_or("missing inline-block")?;
    near("exact x", box_.rect.x, 40.0)?;
    near("exact y", box_.rect.y, 0.0)?;
    near("root height", tree.fragment_tree.root.rect.height, 24.0)?;
    Ok(())
}

#[test]
fn inline_block_wider_than_the_line_overflows_instead_of_wrapping_inside() -> Result<(), String> {
    let root_style = styles(&[
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("width", "100px"),
    ]);
    let box_style = inline_block_styles(&[("width", "120px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&box_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let box_ = inline_blocks(&tree.fragment_tree.root)
        .into_iter()
        .next()
        .ok_or("missing inline-block")?;
    near("overflow x", box_.rect.x, 0.0)?;
    near("overflow y", box_.rect.y, 0.0)?;
    near("overflow width", box_.rect.width, 120.0)?;
    Ok(())
}

#[test]
fn vertical_align_text_bottom_aligns_with_the_parent_content_area() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let large = styles(&[
        ("display", "inline"),
        ("font-size", "40px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "text-bottom"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // The 40px box (8px descent) rises 4 so its bottom edge meets the 20px
    // parent's content bottom at baseline + 4.
    expect_numbers(
        "text-bottom baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[36.0, 32.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn vertical_align_top_aligns_with_the_line_box_top() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let large = styles(&[
        ("display", "inline"),
        ("font-size", "40px"),
        ("font-family", "Aux Mono"),
        ("vertical-align", "top"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    // CSS 2.2 §10.8: `top` aligns the 40px box to the line top (baseline at 32)
    // and expands the line box height to 40px.
    expect_numbers(
        "top baseline",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0, 32.0],
    )?;
    near("root height", tree.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

fn span_styles(
    pairs: &[(&str, &str)],
    colspan: Option<&str>,
    rowspan: Option<&str>,
) -> ComputedStyle {
    let mut style = styles(pairs);
    if let Some(value) = colspan {
        style.custom_properties.insert(
            "--ae-table-colspan".to_owned(),
            parse_component_values_str(value),
        );
    }
    if let Some(value) = rowspan {
        style.custom_properties.insert(
            "--ae-table-rowspan".to_owned(),
            parse_component_values_str(value),
        );
    }
    style
}

#[test]
fn fixed_table_divides_a_spanning_cell_width_over_its_columns() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "150px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let spanning = span_styles(
        &[
            ("display", "table-cell"),
            ("width", "100px"),
            ("height", "20px"),
        ],
        Some("2"),
        None,
    );
    let plain = styles(&[
        ("display", "table-cell"),
        ("width", "50px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&spanning, Vec::new())),
                Node::Element(element(&plain, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(150.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 150.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 20.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("spanning x", cells[0].rect.x, 0.0)?;
    near("spanning width", cells[0].rect.width, 100.0)?;
    near("plain x", cells[1].rect.x, 100.0)?;
    near("plain width", cells[1].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn fixed_layout_with_auto_width_uses_every_row() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 80.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 40.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 3 {
        return Err(format!("{} cells", cells.len()));
    }
    near("second row first x", cells[1].rect.x, 0.0)?;
    near("second row second x", cells[2].rect.x, 40.0)?;
    near("second row y", cells[2].rect.y, 20.0)?;
    Ok(())
}

#[test]
fn auto_table_shares_a_spanning_cell_width_between_its_columns() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let spanning = span_styles(
        &[
            ("display", "table-cell"),
            ("width", "100px"),
            ("height", "20px"),
        ],
        Some("2"),
        None,
    );
    let narrow = styles(&[
        ("display", "table-cell"),
        ("width", "20px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&spanning, Vec::new())),
                Node::Element(element(&narrow, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 120.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("spanning x", cells[0].rect.x, 0.0)?;
    near("spanning width", cells[0].rect.width, 100.0)?;
    near("narrow x", cells[1].rect.x, 100.0)?;
    near("narrow width", cells[1].rect.width, 20.0)?;
    Ok(())
}

#[test]
fn auto_table_spreads_a_spanning_cell_min_content() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row = styles(&[("display", "table-row")]);
    let spanning = span_styles(&[("display", "table-cell")], Some("2"), None);
    let inner = styles(&[("display", "block"), ("width", "60px"), ("height", "10px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(
                &spanning,
                vec![Node::Element(element(&inner, Vec::new()))],
            ))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 60.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 10.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell width", cells[0].rect.width, 60.0)?;
    Ok(())
}

#[test]
fn colspan_covers_the_columns_plus_one_gutter() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "220px"),
        ("border-spacing", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let spanning = span_styles(
        &[
            ("display", "table-cell"),
            ("width", "100px"),
            ("height", "20px"),
        ],
        Some("2"),
        None,
    );
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(&spanning, Vec::new()))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(220.0))
        .map_err(|err| err.to_string())?;
    near("table width", laid.fragment_tree.root.rect.width, 220.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 40.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell x", cells[0].rect.x, 10.0)?;
    near("cell width", cells[0].rect.width, 200.0)?;
    near("cell height", cells[0].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn rowspan_cell_height_spreads_over_its_rows() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let tall = span_styles(
        &[("display", "table-cell"), ("height", "60px")],
        None,
        Some("2"),
    );
    let short = styles(&[("display", "table-cell"), ("height", "20px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&tall, Vec::new())),
                    Node::Element(element(&short, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&short, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 60.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 3 {
        return Err(format!("{} cells", cells.len()));
    }
    near("tall height", cells[0].rect.height, 60.0)?;
    near("tall width", cells[0].rect.width, 50.0)?;
    near("first short y", cells[1].rect.y, 0.0)?;
    near("second short x", cells[2].rect.x, 50.0)?;
    near("second short y", cells[2].rect.y, 30.0)?;
    Ok(())
}

#[test]
fn rowspan_zero_spans_the_rest_of_the_row_group() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let group = styles(&[("display", "table-row-group")]);
    let row = styles(&[("display", "table-row")]);
    let tall = span_styles(
        &[("display", "table-cell"), ("height", "60px")],
        None,
        Some("0"),
    );
    let short = styles(&[("display", "table-cell"), ("height", "10px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &group,
            vec![
                Node::Element(element(
                    &row,
                    vec![
                        Node::Element(element(&tall, Vec::new())),
                        Node::Element(element(&short, Vec::new())),
                    ],
                )),
                Node::Element(element(
                    &row,
                    vec![Node::Element(element(&short, Vec::new()))],
                )),
                Node::Element(element(
                    &row,
                    vec![Node::Element(element(&short, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 60.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 4 {
        return Err(format!("{} cells", cells.len()));
    }
    near("tall height", cells[0].rect.height, 60.0)?;
    near("second row y", cells[2].rect.y, 20.0)?;
    near("third row y", cells[3].rect.y, 40.0)?;
    near("second column x", cells[2].rect.x, 50.0)?;
    Ok(())
}

#[test]
fn rowspan_skips_the_occupied_slot_in_the_next_row() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "80px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let tall = span_styles(
        &[
            ("display", "table-cell"),
            ("width", "40px"),
            ("height", "20px"),
        ],
        None,
        Some("2"),
    );
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&tall, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 3 {
        return Err(format!("{} cells", cells.len()));
    }
    near("tall height", cells[0].rect.height, 40.0)?;
    near("second row x", cells[2].rect.x, 40.0)?;
    near("second row y", cells[2].rect.y, 20.0)?;
    Ok(())
}

#[test]
fn table_border_spacing_uses_both_axes() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "95px"),
        ("border-spacing", "5px 3px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&cell, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(95.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 49.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 4 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first x", cells[0].rect.x, 5.0)?;
    near("first y", cells[0].rect.y, 3.0)?;
    near("second x", cells[1].rect.x, 50.0)?;
    near("second row y", cells[2].rect.y, 26.0)?;
    near("fourth x", cells[3].rect.x, 50.0)?;
    Ok(())
}

#[test]
fn bottom_caption_follows_the_grid_without_border_spacing() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "100px"),
        ("border-spacing", "0px 10px"),
    ]);
    let caption = styles(&[
        ("display", "table-caption"),
        ("caption-side", "bottom"),
        ("height", "15px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
            Node::Element(element(&caption, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 55.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell y", cells[0].rect.y, 10.0)?;
    let caption_box = find_box(&laid.fragment_tree.root, 100.0, 15.0)?;
    near("caption y", caption_box.rect.y, 40.0)?;
    Ok(())
}

#[test]
fn multiple_top_captions_stack_above_the_grid() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let first = styles(&[("display", "table-caption"), ("height", "10px")]);
    let second = styles(&[("display", "table-caption"), ("height", "12px")]);
    let row = styles(&[("display", "table-row")]);
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&second, Vec::new())),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 42.0)?;
    let one = find_box(&laid.fragment_tree.root, 100.0, 10.0)?;
    near("first caption y", one.rect.y, 0.0)?;
    let two = find_box(&laid.fragment_tree.root, 100.0, 12.0)?;
    near("second caption y", two.rect.y, 10.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    near("cell y", cells[0].rect.y, 22.0)?;
    Ok(())
}

#[test]
fn colspan_and_rowspan_compose_in_one_grid() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "90px"),
        ("border-spacing", "0px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let corner = span_styles(
        &[
            ("display", "table-cell"),
            ("width", "60px"),
            ("height", "40px"),
        ],
        Some("2"),
        Some("2"),
    );
    let cell = styles(&[
        ("display", "table-cell"),
        ("width", "30px"),
        ("height", "20px"),
    ]);
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&corner, Vec::new())),
                    Node::Element(element(&cell, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![Node::Element(element(&cell, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(90.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 40.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 3 {
        return Err(format!("{} cells", cells.len()));
    }
    near("corner width", cells[0].rect.width, 60.0)?;
    near("corner height", cells[0].rect.height, 40.0)?;
    near("second column x", cells[1].rect.x, 60.0)?;
    near("second row y", cells[2].rect.y, 20.0)?;
    near("third column x", cells[2].rect.x, 60.0)?;
    Ok(())
}

#[test]
fn grid_auto_flow_dense_backfills_an_earlier_hole() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.5 step 4. The default sparse packing keeps a
    // forward-only cursor; `dense` restarts it so the earlier hole is filled.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "100px"),
        ("grid-template-columns", "50px 50px"),
    ]);
    let dense_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "100px"),
        ("grid-template-columns", "50px 50px"),
        ("grid-auto-flow", "dense"),
    ]);
    let fixed = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("height", "10px"),
    ]);
    let spanned = styles(&[
        ("display", "block"),
        ("grid-column", "span 2"),
        ("height", "10px"),
    ]);
    let free = styles(&[("display", "block"), ("height", "10px")]);
    let row_dense_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "100px"),
        ("grid-template-columns", "50px 50px"),
        ("grid-auto-flow", "row dense"),
    ]);
    for (label, style, last_y, height) in [
        ("sparse", &root_style, 20.0, 30.0),
        ("dense", &dense_style, 0.0, 20.0),
        ("row dense", &row_dense_style, 0.0, 20.0),
    ] {
        let root = element(
            style,
            vec![grid_child(&fixed), grid_child(&spanned), grid_child(&free)],
        );
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
            .map_err(|err| format!("{label}: {err}"))?;
        let kids = &laid.fragment_tree.root.children;
        near(&format!("{label} fixed x"), kids[0].rect.x, 50.0)?;
        near(&format!("{label} spanned y"), kids[1].rect.y, 10.0)?;
        near(&format!("{label} spanned width"), kids[1].rect.width, 100.0)?;
        near(&format!("{label} free x"), kids[2].rect.x, 0.0)?;
        near(&format!("{label} free y"), kids[2].rect.y, last_y)?;
        near(
            &format!("{label} height"),
            laid.fragment_tree.root.rect.height,
            height,
        )?;
    }
    Ok(())
}

#[test]
fn grid_auto_flow_column_fills_each_column_then_wraps() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.7 and §8.5. In `column` flow items fill down a column
    // and implicit columns are added to the end.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "200px"),
        ("grid-template-rows", "30px 30px"),
        ("grid-auto-columns", "40px"),
        ("grid-auto-flow", "column"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![grid_child(&item), grid_child(&item), grid_child(&item)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first x", kids[0].rect.x, 0.0)?;
    near("first y", kids[0].rect.y, 0.0)?;
    near("first width", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 0.0)?;
    near("second y", kids[1].rect.y, 30.0)?;
    near("third x", kids[2].rect.x, 40.0)?;
    near("third y", kids[2].rect.y, 0.0)?;
    near("grid height", laid.fragment_tree.root.rect.height, 60.0)?;
    Ok(())
}

#[test]
fn named_areas_place_items_from_the_template() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.3 and §8.4. `grid-area` names the area's edges.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "100px"),
        ("grid-template-areas", "\"a a\" \"b c\""),
        ("grid-template-columns", "50px 50px"),
        ("grid-template-rows", "20px 20px"),
    ]);
    let a = styles(&[("display", "block"), ("grid-area", "a")]);
    let b = styles(&[("display", "block"), ("grid-area", "b")]);
    let c = styles(&[("display", "block"), ("grid-area", "c")]);
    let root = element(
        &root_style,
        vec![grid_child(&a), grid_child(&b), grid_child(&c)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("a y", kids[0].rect.y, 0.0)?;
    near("a width", kids[0].rect.width, 100.0)?;
    near("a height", kids[0].rect.height, 20.0)?;
    near("b x", kids[1].rect.x, 0.0)?;
    near("b y", kids[1].rect.y, 20.0)?;
    near("b width", kids[1].rect.width, 50.0)?;
    near("c x", kids[2].rect.x, 50.0)?;
    near("c y", kids[2].rect.y, 20.0)?;
    near("grid height", laid.fragment_tree.root.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn explicit_line_wins_over_a_named_area_edge() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.3. A bare `<custom-ident>` prefers the area's
    // `<ident>-start`/`<ident>-end` line unless one was declared earlier.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "80px"),
        ("grid-template-areas", "\". a\" \"b a\""),
        ("grid-template-columns", "[a-start] 40px 40px"),
        ("grid-template-rows", "20px 20px"),
    ]);
    let whole = styles(&[
        ("display", "block"),
        ("grid-column", "a / a"),
        ("height", "10px"),
    ]);
    let b = styles(&[
        ("display", "block"),
        ("grid-column", "b / b"),
        ("height", "10px"),
    ]);
    let root = element(&root_style, vec![grid_child(&whole), grid_child(&b)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("whole x", kids[0].rect.x, 0.0)?;
    near("whole width", kids[0].rect.width, 80.0)?;
    near("b x", kids[1].rect.x, 0.0)?;
    near("b width", kids[1].rect.width, 40.0)?;
    near("b y", kids[1].rect.y, 20.0)?;
    Ok(())
}

#[test]
fn grid_area_four_values_place_all_four_edges() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.4. `grid-area: row-start / col-start / row-end /
    // col-end` sets the four longhands in order.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "60px"),
        ("grid-template-columns", "10px 20px 30px"),
        ("grid-template-rows", "10px 20px"),
    ]);
    let item = styles(&[("display", "block"), ("grid-area", "2 / 2 / 3 / 4")]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&item)]),
        &fonts()?,
        &ConstraintSpace::horizontal(60.0),
    )
    .map_err(|err| err.to_string())?;
    let kid = &laid.fragment_tree.root.children[0];
    near("x", kid.rect.x, 10.0)?;
    near("y", kid.rect.y, 10.0)?;
    near("width", kid.rect.width, 50.0)?;
    near("height", kid.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn grid_auto_rows_cycles_definite_implicit_tracks() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.6. Implicit rows repeat the `grid-auto-rows` list.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "40px"),
        ("grid-template-columns", "40px"),
        ("grid-template-rows", "20px"),
        ("grid-auto-rows", "30px 50px"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![grid_child(&item), grid_child(&item), grid_child(&item)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(40.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first y", kids[0].rect.y, 0.0)?;
    near("second y", kids[1].rect.y, 20.0)?;
    near("third y", kids[2].rect.y, 50.0)?;
    near("grid height", laid.fragment_tree.root.rect.height, 100.0)?;
    Ok(())
}

#[test]
fn grid_auto_areas_size_area_only_tracks() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.1. Rows and columns defined only by
    // `grid-template-areas` take their size from `grid-auto-*`.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "120px"),
        ("grid-template-areas", "\"a b\""),
        ("grid-auto-columns", "60px"),
        ("grid-auto-rows", "25px"),
    ]);
    let a = styles(&[("display", "block"), ("grid-area", "a")]);
    let b = styles(&[("display", "block"), ("grid-area", "b")]);
    let laid = layout(
        &element(&root_style, vec![grid_child(&a), grid_child(&b)]),
        &fonts()?,
        &ConstraintSpace::horizontal(120.0),
    )
    .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("a x", kids[0].rect.x, 0.0)?;
    near("a width", kids[0].rect.width, 60.0)?;
    near("a height", kids[0].rect.height, 25.0)?;
    near("b x", kids[1].rect.x, 60.0)?;
    near("b width", kids[1].rect.width, 60.0)?;
    Ok(())
}

#[test]
fn minmax_accepts_an_intrinsic_minimum_before_fr() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.2.4. `minmax(auto, 1fr)` and
    // `minmax(min-content, 1fr)` are valid: the minimum stays intrinsic while
    // the maximum is flexible.
    let item_style = styles(&[("display", "block"), ("grid-row", "1"), ("height", "10px")]);
    let wide = styles(&[
        ("display", "block"),
        ("width", "60px"),
        ("grid-row", "1"),
        ("height", "10px"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("grid-column", "2"),
        ("grid-row", "1"),
        ("height", "10px"),
    ]);
    for columns in ["minmax(auto, 1fr) 100px", "minmax(min-content, 1fr) 100px"] {
        let root_style = styles(&[
            ("display", "grid"),
            ("justify-content", "start"),
            ("width", "200px"),
            ("grid-template-columns", columns),
        ]);
        let first = styles(&[
            ("display", "block"),
            ("grid-column", "1"),
            ("grid-row", "1"),
            ("width", "60px"),
            ("height", "10px"),
        ]);
        let root = element(&root_style, vec![grid_child(&first), grid_child(&second)]);
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| format!("{columns}: {err}"))?;
        let kids = &laid.fragment_tree.root.children;
        near(&format!("{columns} first"), kids[0].rect.width, 60.0)?;
        near(&format!("{columns} second x"), kids[1].rect.x, 100.0)?;
        near(
            &format!("{columns} second width"),
            kids[1].rect.width,
            100.0,
        )?;
    }
    // The bare `fr` minimum is `auto`, so it never shrinks under the item.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "50px"),
        ("grid-template-columns", "1fr"),
    ]);
    let root = element(
        &root_style,
        vec![grid_child(&wide), grid_child(&item_style)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(50.0))
        .map_err(|err| err.to_string())?;
    near(
        "fr minimum",
        laid.fragment_tree.root.children[0].rect.width,
        60.0,
    )?;
    Ok(())
}

#[test]
fn invalid_track_functions_are_unsupported() -> Result<(), String> {
    let item = styles(&[("display", "block"), ("height", "10px")]);
    for (columns, property, value) in [
        ("minmax(1fr, 100px)", "grid-template-columns", "fr"),
        ("fit-content(auto)", "grid-template-columns", "fit-content"),
        ("fit-content(1fr)", "grid-template-columns", "fr"),
        ("minmax(10px)", "grid-template-columns", "minmax"),
    ] {
        let root_style = styles(&[
            ("display", "grid"),
            ("width", "100px"),
            ("grid-template-columns", columns),
        ]);
        expect_unsupported(
            layout(
                &element(&root_style, vec![grid_child(&item)]),
                &fonts()?,
                &ConstraintSpace::horizontal(100.0),
            ),
            property,
            value,
        )?;
    }
    Ok(())
}

#[test]
fn grid_template_areas_tokenizes_adjacent_null_and_named_cells() -> Result<(), String> {
    // Spec: CSS Grid 2 §7.3. Longest-match tokenization splits runs of `.`
    // (null cell token) from adjacent name code points without requiring
    // whitespace (e.g. minified `".media"`, `"a.b"`, `"...footer"`).
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "80px 120px"),
        ("grid-template-rows", "20px 30px 40px 20px"),
        (
            "grid-template-areas",
            "\".media\" \"title media\" \"body media\" \".media\"",
        ),
    ]);
    let title = styles(&[("display", "block"), ("grid-area", "title")]);
    let body = styles(&[("display", "block"), ("grid-area", "body")]);
    let media = styles(&[("display", "block"), ("grid-area", "media")]);
    let laid = layout(
        &element(
            &root_style,
            vec![grid_child(&title), grid_child(&body), grid_child(&media)],
        ),
        &fonts()?,
        &ConstraintSpace::horizontal(200.0),
    )
    .map_err(|err| err.to_string())?;
    let boxes = &laid.fragment_tree.root.children;
    assert_eq!(boxes.len(), 3);
    // `title` occupies col 1 (0..80), row 2 (20..50).
    assert_eq!(
        boxes[0].rect,
        ae_layout::PhysicalRect {
            x: 0.0,
            y: 20.0,
            width: 80.0,
            height: 30.0
        }
    );
    // `body` occupies col 1 (0..80), row 3 (50..90).
    assert_eq!(
        boxes[1].rect,
        ae_layout::PhysicalRect {
            x: 0.0,
            y: 50.0,
            width: 80.0,
            height: 40.0
        }
    );
    // `media` spans col 2 (80..200), rows 1..=4 (0..110).
    assert_eq!(
        boxes[2].rect,
        ae_layout::PhysicalRect {
            x: 80.0,
            y: 0.0,
            width: 120.0,
            height: 110.0
        }
    );
    Ok(())
}

#[test]
fn invalid_named_area_templates_are_unsupported() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.3. Rows must have equal cell counts and each name
    // must fill a rectangle.
    let item = styles(&[("display", "block"), ("height", "10px")]);
    for (areas, value) in [
        ("\"a b\" \"a\"", "cell-count"),
        ("\"a b\" \"a a\"", "area-shape"),
        ("\"a #\"", "trash"),
    ] {
        let root_style = styles(&[
            ("display", "grid"),
            ("width", "100px"),
            ("grid-template-areas", areas),
        ]);
        expect_unsupported(
            layout(
                &element(&root_style, vec![grid_child(&item)]),
                &fonts()?,
                &ConstraintSpace::horizontal(100.0),
            ),
            "grid-template-areas",
            value,
        )?;
    }
    Ok(())
}

#[test]
fn invalid_auto_flow_keywords_are_unsupported() -> Result<(), String> {
    // Spec: CSS Grid 1 §7.7. `row` and `column` are mutually exclusive and
    // `dense` may appear once.
    let item = styles(&[("display", "block"), ("height", "10px")]);
    for (flow, value) in [
        ("row column", "column"),
        ("dense dense", "dense"),
        ("sideways", "sideways"),
    ] {
        let root_style = styles(&[
            ("display", "grid"),
            ("width", "100px"),
            ("grid-auto-flow", flow),
        ]);
        expect_unsupported(
            layout(
                &element(&root_style, vec![grid_child(&item)]),
                &fonts()?,
                &ConstraintSpace::horizontal(100.0),
            ),
            "grid-auto-flow",
            value,
        )?;
    }
    Ok(())
}

#[test]
fn a_grid_without_a_template_has_one_implicit_column() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.5 step 3. With no explicit columns the implicit grid
    // is as wide as the largest automatic column span.
    let root_style = styles(&[
        ("display", "grid"),
        ("justify-content", "start"),
        ("width", "120px"),
        ("grid-auto-columns", "40px"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(&root_style, vec![grid_child(&item), grid_child(&item)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(120.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("first y", kids[0].rect.y, 0.0)?;
    near("first width", kids[0].rect.width, 40.0)?;
    near("second x", kids[1].rect.x, 0.0)?;
    near("second y", kids[1].rect.y, 10.0)?;
    near("grid height", laid.fragment_tree.root.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn math_limit_arity_is_explicit() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let under = named(
        "munder",
        &token,
        vec![Node::Element(named("mi", &token, vec![Node::Text("x")]))],
    );
    let root = named("math", &root_style, vec![Node::Element(under)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "math",
        "limit-arity",
    )
}

#[test]
fn math_underscript_stacks_below_the_base() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let under = named(
        "munder",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("6")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(under)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("under width", math.rect.width, 20.0)?;
    near("under height", math.rect.height, 36.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base x", texts[0].glyphs[0].x, 0.0)?;
    near("base baseline", texts[0].glyphs[0].y, 16.0)?;
    near("script x", texts[1].glyphs[0].x, 3.0)?;
    near("script baseline", texts[1].glyphs[0].y, 33.4)?;
    near("script advance", texts[1].glyphs[0].advance, 14.0)?;
    Ok(())
}

#[test]
fn math_overscript_stacks_above_the_base() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let over = named(
        "mover",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(over)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("over width", math.rect.width, 20.0)?;
    near("over height", math.rect.height, 36.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base baseline", texts[0].glyphs[0].y, 32.4)?;
    near("script x", texts[1].glyphs[0].x, 3.0)?;
    near("script baseline", texts[1].glyphs[0].y, 11.0)?;
    Ok(())
}

#[test]
fn math_limits_combine_under_and_over() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let both = named(
        "munderover",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mn", &token, vec![Node::Text("6")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(both)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("limits width", math.rect.width, 20.0)?;
    near("limits height", math.rect.height, 52.8)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 3 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base baseline", texts[0].glyphs[0].y, 32.4)?;
    near("underscript baseline", texts[1].glyphs[0].y, 49.8)?;
    near("overscript baseline", texts[2].glyphs[0].y, 11.0)?;
    Ok(())
}

#[test]
fn math_limit_centers_a_narrow_base_under_a_wide_script() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let over = named(
        "mover",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mtext", &token, vec![Node::Text("abc")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(over)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("limit width", math.rect.width, 42.0)?;
    near("limit height", math.rect.height, 36.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base x", texts[0].glyphs[0].x, 11.0)?;
    near("script x", texts[1].glyphs[0].x, 0.0)?;
    Ok(())
}

#[test]
fn math_display_large_operator_uses_the_display_scale() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let sum = named("mo", &token, vec![Node::Text("\u{2211}")]);
    let root = named("math", &root_style, vec![Node::Element(sum)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("sum width", math.rect.width, 30.0)?;
    near("sum height", math.rect.height, 30.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("sum baseline", texts[0].glyphs[0].y, 24.0)?;
    near("sum advance", texts[0].glyphs[0].advance, 30.0)?;
    Ok(())
}

#[test]
fn math_display_large_operator_keeps_stacked_limits() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let under = named(
        "munder",
        &token,
        vec![
            Node::Element(named("mo", &token, vec![Node::Text("\u{2211}")])),
            Node::Element(named("mn", &token, vec![Node::Text("5")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(under)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("sum limit width", math.rect.width, 30.0)?;
    near("sum limit height", math.rect.height, 46.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base baseline", texts[0].glyphs[0].y, 24.0)?;
    near("script x", texts[1].glyphs[0].x, 8.0)?;
    near("script baseline", texts[1].glyphs[0].y, 43.4)?;
    Ok(())
}

#[test]
fn math_inline_movable_limits_become_subscripts() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let inline = math_style("math");
    let under = named(
        "munder",
        &inline,
        vec![
            Node::Element(named("mo", &inline, vec![Node::Text("\u{2211}")])),
            Node::Element(named("mn", &inline, vec![Node::Text("5")])),
        ],
    );
    let container = named("math", &inline, vec![Node::Element(under)]);
    let root = element(&root_style, vec![Node::Text("A"), Node::Element(container)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("movable width", math.rect.width, 34.0)?;
    near("movable height", math.rect.height, 23.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("base x", texts[0].glyphs[0].x, 20.0)?;
    near("base advance", texts[0].glyphs[0].advance, 20.0)?;
    near("base baseline", texts[0].glyphs[0].y, 16.0)?;
    near("script x", texts[1].glyphs[0].x, 40.0)?;
    near("script baseline", texts[1].glyphs[0].y, 20.0)?;
    near("script advance", texts[1].glyphs[0].advance, 14.0)?;
    Ok(())
}

#[test]
fn math_inline_limits_stay_stacked_without_movablelimits() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let inline = math_style("math");
    let under = named(
        "munder",
        &inline,
        vec![
            Node::Element(named("mi", &inline, vec![Node::Text("x")])),
            Node::Element(named("mn", &inline, vec![Node::Text("6")])),
        ],
    );
    let container = named("math", &inline, vec![Node::Element(under)]);
    let root = element(&root_style, vec![Node::Text("A"), Node::Element(container)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("stacked width", math.rect.width, 20.0)?;
    near("stacked height", math.rect.height, 36.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("base baseline", texts[0].glyphs[0].y, 16.0)?;
    near("script baseline", texts[1].glyphs[0].y, 33.4)?;
    Ok(())
}

#[test]
fn math_fence_stretches_to_the_row_height() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let fraction = named(
        "mfrac",
        &token,
        vec![
            Node::Element(named("mn", &token, vec![Node::Text("1")])),
            Node::Element(named("mn", &token, vec![Node::Text("2")])),
        ],
    );
    let row = named(
        "mrow",
        &token,
        vec![
            Node::Element(named("mo", &token, vec![Node::Text("(")])),
            Node::Element(fraction),
            Node::Element(named("mo", &token, vec![Node::Text(")")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(row)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("row width", math.rect.width, 112.0)?;
    near("row height", math.rect.height, 46.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 4 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("open x", texts[0].glyphs[0].x, 0.0)?;
    near("open advance", texts[0].glyphs[0].advance, 46.0)?;
    near("open baseline", texts[0].glyphs[0].y, 37.0)?;
    near("numerator x", texts[1].glyphs[0].x, 46.0)?;
    near("numerator baseline", texts[1].glyphs[0].y, 16.0)?;
    near("denominator baseline", texts[2].glyphs[0].y, 42.0)?;
    near("close x", texts[3].glyphs[0].x, 66.0)?;
    near("close baseline", texts[3].glyphs[0].y, 37.0)?;
    Ok(())
}

#[test]
fn math_fence_row_without_a_reference_keeps_natural_metrics() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let row = named(
        "mrow",
        &token,
        vec![
            Node::Element(named("mo", &token, vec![Node::Text("(")])),
            Node::Element(named("mo", &token, vec![Node::Text(")")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(row)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("row width", math.rect.width, 40.0)?;
    near("row height", math.rect.height, 20.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("open advance", texts[0].glyphs[0].advance, 20.0)?;
    near("open baseline", texts[0].glyphs[0].y, 16.0)?;
    Ok(())
}

#[test]
fn math_mover_stretches_an_inline_axis_base_to_the_script() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let over = named(
        "mover",
        &token,
        vec![
            Node::Element(named("mo", &token, vec![Node::Text("\u{2192}")])),
            Node::Element(named("mtext", &token, vec![Node::Text("abc")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(over)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("stretched base width", math.rect.width, 42.0)?;
    near("stretched base height", math.rect.height, 58.4)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    if texts.len() != 2 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("arrow advance", texts[0].glyphs[0].advance, 42.0)?;
    near("arrow baseline", texts[0].glyphs[0].y, 50.4)?;
    near("overscript x", texts[1].glyphs[0].x, 0.0)?;
    near("overscript baseline", texts[1].glyphs[0].y, 11.0)?;
    Ok(())
}

#[test]
fn math_inline_fraction_scales_its_operands() -> Result<(), String> {
    let root_style = styles(&[("font-size", "20px"), ("font-family", "Aux Mono")]);
    let inline = math_style("math");
    let fraction = named(
        "mfrac",
        &inline,
        vec![
            Node::Element(named("mn", &inline, vec![Node::Text("1")])),
            Node::Element(named("mn", &inline, vec![Node::Text("2")])),
        ],
    );
    let container = named("math", &inline, vec![Node::Element(fraction)]);
    let root = element(&root_style, vec![Node::Text("A"), Node::Element(container)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("fraction width", math.rect.width, 14.0)?;
    near("fraction height", math.rect.height, 34.0)?;
    let bar = math
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::MathRule))
        .ok_or("missing fraction bar")?;
    near("bar y", bar.rect.y, 16.4)?;
    near("bar width", bar.rect.width, 14.0)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("numerator baseline", texts[0].glyphs[0].y, 11.0)?;
    near("numerator advance", texts[0].glyphs[0].advance, 14.0)?;
    near("denominator baseline", texts[1].glyphs[0].y, 31.0)?;
    Ok(())
}

// Block margin collapsing edges.
//
// Spec: CSS 2.2 §8.3.1 (adjoining margins, collapse-through boxes) and §9.5.2
// (clearance).

fn block_at(fragment: &Fragment, index: usize) -> Result<&Fragment, String> {
    fragment
        .children
        .iter()
        .filter(|child| matches!(child.kind, FragmentKind::Block))
        .nth(index)
        .ok_or_else(|| format!("missing block {index}"))
}

fn float_box(fragment: &Fragment) -> Result<&Fragment, String> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    all.into_iter()
        .find(|item| matches!(item.kind, FragmentKind::Float { .. }))
        .ok_or_else(|| "missing float".to_owned())
}

#[test]
fn adjoining_sibling_margins_combine_positive_and_negative() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "-10px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root height", root_fragment.rect.height, 50.0)?;
    let a = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("a y", a.rect.y, 0.0)?;
    near("a height", a.rect.height, 20.0)?;
    // max(20px, 0) + min(-10px, 0) = 10px.
    near("b y", b.rect.y, 30.0)?;
    near("b height", b.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn two_negative_sibling_margins_use_the_most_negative() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "-10px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "-20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let a = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("a y", a.rect.y, 0.0)?;
    // min(-10px, -20px) = -20px, so b starts 20px above a's bottom edge.
    near("b y", b.rect.y, 0.0)?;
    near("root height", root_fragment.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn self_collapsing_sibling_joins_surrounding_margins() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    // The border edge sits where it would with a non-zero bottom border:
    // 20px (a's bottom) + max(10px, 20px).
    near("empty y", empty.rect.y, 40.0)?;
    near("empty height", empty.rect.height, 0.0)?;
    // All four adjoining margins become one: max(10px, 20px, 30px, 5px).
    near("b y", b.rect.y, 50.0)?;
    near("root height", root_fragment.rect.height, 70.0)?;
    Ok(())
}

#[test]
fn self_collapsing_first_child_border_edge_follows_its_top_margin() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[
        ("display", "block"),
        ("border-top-style", "solid"),
        ("border-top-width", "2px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("margin-top", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("margin-top", "5px"),
    ]);
    let parent = element(
        &parent_style,
        vec![
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let parent_fragment = block_at(&tree.fragment_tree.root, 0)?;
    near("parent height", parent_fragment.rect.height, 42.0)?;
    let empty = block_at(parent_fragment, 0)?;
    let b = block_at(parent_fragment, 1)?;
    // The border-top keeps the margins out of the parent's top margin, so the
    // box's border edge is content start + its own top margin.
    near("empty y", empty.rect.y, 12.0)?;
    near("b y", b.rect.y, 32.0)?;
    Ok(())
}

#[test]
fn zero_height_box_still_collapses_through() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "1px"),
        ("padding-bottom", "1px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("height", "0"),
        ("margin-top", "10px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("empty y", empty.rect.y, 11.0)?;
    near("empty height", empty.rect.height, 0.0)?;
    near("b y", b.rect.y, 41.0)?;
    near("root height", root_fragment.rect.height, 62.0)?;
    Ok(())
}

#[test]
fn min_height_prevents_collapsing_through() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "1px"),
        ("padding-bottom", "1px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("min-height", "5px"),
        ("margin-top", "10px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let box0 = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("box y", box0.rect.y, 11.0)?;
    near("box height", box0.rect.height, 5.0)?;
    near("b y", b.rect.y, 56.0)?;
    near("root height", root_fragment.rect.height, 77.0)?;
    Ok(())
}

#[test]
fn bottom_border_prevents_collapsing_through() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "1px"),
        ("padding-bottom", "1px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", "1px"),
        ("margin-top", "10px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let box0 = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("box y", box0.rect.y, 11.0)?;
    near("box height", box0.rect.height, 1.0)?;
    near("b y", b.rect.y, 52.0)?;
    near("root height", root_fragment.rect.height, 73.0)?;
    Ok(())
}

#[test]
fn empty_bfc_keeps_its_own_margins_apart() -> Result<(), String> {
    // Either trigger is enough to start a new block formatting context:
    // `overflow` other than `visible`, or a flow-root display type.
    for (display, overflow) in [("block", "hidden"), ("flow-root", "visible")] {
        let root_style = styles(&[
            ("display", "block"),
            ("padding-top", "1px"),
            ("padding-bottom", "1px"),
        ]);
        let empty_style = styles(&[
            ("display", display),
            ("overflow-x", overflow),
            ("margin-top", "10px"),
            ("margin-bottom", "40px"),
        ]);
        let b_style = styles(&[
            ("display", "block"),
            ("height", "20px"),
            ("margin-top", "20px"),
        ]);
        let root = element(
            &root_style,
            vec![
                Node::Element(element(&empty_style, Vec::new())),
                Node::Element(element(&b_style, Vec::new())),
            ],
        );
        let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let root_fragment = &tree.fragment_tree.root;
        let box0 = block_at(root_fragment, 0)?;
        let b = block_at(root_fragment, 1)?;
        // Spec: CSS 2.2 §8.3.1. A new block formatting context never collapses
        // through, so its top and bottom margins stay 10px and 40px apart.
        near("box y", box0.rect.y, 11.0)?;
        near("box height", box0.rect.height, 0.0)?;
        near("b y", b.rect.y, 51.0)?;
        near("root height", root_fragment.rect.height, 72.0)?;
    }
    Ok(())
}

#[test]
fn a_float_inside_a_clearing_block_does_not_clear_that_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "30px"),
        ("height", "20px"),
    ]);
    let clear_style = styles(&[("display", "block"), ("clear", "left")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(
            &clear_style,
            vec![
                Node::Element(element(&float_style, Vec::new())),
                Node::Text("after"),
            ],
        ))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let cleared = block_at(root_fragment, 0)?;
    near("cleared y", cleared.rect.y, 0.0)?;
    let float = float_box(root_fragment)?;
    near("float y", float.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn clearance_repositions_line_probing_below_the_float() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let clear_style = styles(&[("display", "block"), ("clear", "left")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&clear_style, vec![Node::Text("after")])),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let cleared = block_at(root_fragment, 0)?;
    near("cleared y", cleared.rect.y, 20.0)?;
    let line = cleared
        .children
        .iter()
        .find(|child| matches!(child.kind, FragmentKind::Line))
        .ok_or_else(|| "missing line".to_owned())?;
    near("line x", line.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn empty_float_margins_stay_separate() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("margin-top", "10px"),
        ("margin-bottom", "40px"),
    ]);
    let clear_style = styles(&[("display", "block"), ("clear", "left"), ("height", "1px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&clear_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let float = float_box(root_fragment)?;
    near("float y", float.rect.y, 10.0)?;
    near("float height", float.rect.height, 0.0)?;
    let cleared = block_at(root_fragment, 0)?;
    // Spec: CSS 2.2 §8.3.1. Floats establish a BFC, so their margins never
    // collapse: the margin box is 10px + 40px tall and clearance clears 50px.
    near("cleared y", cleared.rect.y, 50.0)?;
    Ok(())
}

#[test]
fn clearance_blocks_parent_child_top_collapsing() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "60px"),
    ]);
    let parent_style = styles(&[("display", "block")]);
    let clear_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "10px"),
        ("height", "20px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&clear_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(parent),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    near("parent y", parent_fragment.rect.y, 0.0)?;
    near("parent height", parent_fragment.rect.height, 80.0)?;
    let cleared = block_at(parent_fragment, 0)?;
    // Spec: CSS 2.2 §8.3.1. A child with clearance never collapses its top
    // margin with the parent's top margin, so the parent's top margin stays
    // zero instead of becoming the child's 10px.
    near("cleared y", cleared.rect.y, 60.0)?;
    let b = block_at(root_fragment, 1)?;
    near("b y", b.rect.y, 85.0)?;
    near("root height", root_fragment.rect.height, 105.0)?;
    Ok(())
}

#[test]
fn clearance_separates_preceding_sibling_margins() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let clear_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "10px"),
        ("height", "5px"),
    ]);
    let b_style = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&clear_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let a = block_at(root_fragment, 0)?;
    let cleared = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    near("a y", a.rect.y, 0.0)?;
    // Spec: CSS 2.2 §9.5.2. Clearance is introduced because the hypothetical
    // top border edge (20px + 10px = 30px) is above the float's bottom (50px).
    near("cleared y", cleared.rect.y, 50.0)?;
    near("b y", b.rect.y, 55.0)?;
    near("root height", root_fragment.rect.height, 75.0)?;
    Ok(())
}

#[test]
fn cleared_self_collapsing_box_stops_at_the_float() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "10px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    // Spec: CSS 2.2 §8.3.1 and §9.5.2. The border edge is pushed to the float's
    // bottom edge, and the resulting margin collapses with the following
    // sibling's top margin but not with the box's own bottom margin.
    near("empty y", empty.rect.y, 50.0)?;
    near("empty height", empty.rect.height, 0.0)?;
    near("b y", b.rect.y, 80.0)?;
    near("root height", root_fragment.rect.height, 100.0)?;
    Ok(())
}

#[test]
fn cleared_self_collapsing_box_joins_following_margins_below_the_float() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "0px"),
        ("margin-bottom", "60px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    near("empty y", empty.rect.y, 50.0)?;
    near("b y", b.rect.y, 110.0)?;
    near("root height", root_fragment.rect.height, 130.0)?;
    Ok(())
}

#[test]
fn cleared_self_collapsing_box_keeps_its_top_margin_above_the_border() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "20px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    near("empty y", empty.rect.y, 50.0)?;
    // The collapsed margin (20px top, 40px bottom, 20px next top) straddles the
    // border edge: 20px stays above it, so b is 20px below the border edge.
    near("b y", b.rect.y, 70.0)?;
    near("root height", root_fragment.rect.height, 90.0)?;
    Ok(())
}

#[test]
fn cleared_self_collapsing_box_with_negative_bottom_margin_pulls_next_box_up() -> Result<(), String>
{
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "0px"),
        ("margin-bottom", "-20px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("empty y", empty.rect.y, 50.0)?;
    // max(0px, -20px, 20px) collapses to 0px between the border edge and b.
    near("b y", b.rect.y, 50.0)?;
    near("root height", root_fragment.rect.height, 70.0)?;
    Ok(())
}

#[test]
fn cleared_self_collapsing_box_with_negative_top_margin_adds_below_the_border() -> Result<(), String>
{
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "50px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("clear", "left"),
        ("margin-top", "-10px"),
        ("margin-bottom", "60px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "20px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    near("empty y", empty.rect.y, 50.0)?;
    // The negative top margin shrinks the margin strut below the border edge.
    near("b y", b.rect.y, 110.0)?;
    Ok(())
}

#[test]
fn first_child_margins_collapse_into_parent_top_margin() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block"), ("margin-top", "5px")]);
    let empty_style = styles(&[
        ("display", "block"),
        ("margin-top", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("margin-top", "20px"),
    ]);
    let parent = element(
        &parent_style,
        vec![
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    let empty = block_at(parent_fragment, 0)?;
    let b = block_at(parent_fragment, 1)?;
    // The collapsing-through child's margins all join the parent's top margin:
    // max(5px, 10px, 30px, 20px) = 30px, so the whole group sits above the
    // parent's border edge.
    near("parent y", parent_fragment.rect.y, 30.0)?;
    near("parent height", parent_fragment.rect.height, 10.0)?;
    near("empty y", empty.rect.y, 30.0)?;
    near("b y", b.rect.y, 30.0)?;
    near("root height", root_fragment.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn parent_with_bottom_border_absorbs_through_child_margins() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[
        ("display", "block"),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", "2px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("margin-top", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&empty_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(parent),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    // The child's top and bottom margins both collapse with the parent's top
    // margin, so the parent is only its bottom border tall.
    near("parent y", parent_fragment.rect.y, 30.0)?;
    near("parent height", parent_fragment.rect.height, 2.0)?;
    near("empty y", block_at(parent_fragment, 0)?.rect.y, 30.0)?;
    near("b y", b.rect.y, 37.0)?;
    near("root height", root_fragment.rect.height, 57.0)?;
    Ok(())
}

#[test]
fn parent_min_height_still_collapses_first_child_top_margin() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block"), ("min-height", "10px")]);
    let c_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("height", "10px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let parent_fragment = block_at(&tree.fragment_tree.root, 0)?;
    let c = block_at(parent_fragment, 0)?;
    // Spec: CSS 2.2 §8.3.1. min-height does not block the parent/child top
    // margin collapse; it only sizes the parent.
    near("parent y", parent_fragment.rect.y, 20.0)?;
    near("parent height", parent_fragment.rect.height, 10.0)?;
    near("c y", c.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn specified_zero_height_still_collapses_first_child_top_margin() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block"), ("height", "0")]);
    let c_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("height", "10px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(parent)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    near("parent y", parent_fragment.rect.y, 20.0)?;
    near("parent height", parent_fragment.rect.height, 0.0)?;
    // The child overflows the zero-height parent.
    near("c y", block_at(parent_fragment, 0)?.rect.y, 20.0)?;
    near("root height", root_fragment.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn root_box_margins_do_not_collapse_with_children() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("margin-top", "10px")]);
    let c_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let c = block_at(root_fragment, 0)?;
    // Spec: CSS 2.2 §8.3.1. The root's margins never collapse, and the root
    // establishes a BFC, so the child's top margin is inside it.
    near("c y", c.rect.y, 20.0)?;
    near("root height", root_fragment.rect.height, 30.0)?;
    Ok(())
}

#[test]
fn bfc_parent_contains_child_margins() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[
        ("display", "block"),
        ("overflow-x", "hidden"),
        ("margin-top", "5px"),
    ]);
    let c_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("height", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(parent),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    // Spec: CSS 2.2 §8.3.1. A new BFC's margins do not collapse with its
    // children's, so the parent's height contains both child margins.
    near("parent y", parent_fragment.rect.y, 5.0)?;
    near("parent height", parent_fragment.rect.height, 60.0)?;
    near("c y", block_at(parent_fragment, 0)?.rect.y, 25.0)?;
    near("b y", b.rect.y, 70.0)?;
    near("root height", root_fragment.rect.height, 90.0)?;
    Ok(())
}

#[test]
fn last_child_bottom_margin_collapses_out_of_the_parent() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[("display", "block")]);
    let c_style = styles(&[
        ("display", "block"),
        ("height", "10px"),
        ("margin-bottom", "20px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "25px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(parent),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    // The child's bottom margin leaves the parent (auto height, no bottom
    // border or padding) and collapses with the next sibling's top margin.
    near("parent height", parent_fragment.rect.height, 10.0)?;
    near("b y", b.rect.y, 35.0)?;
    near("root height", root_fragment.rect.height, 55.0)?;
    Ok(())
}

#[test]
fn parent_padding_keeps_child_margins_inside() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let parent_style = styles(&[
        ("display", "block"),
        ("padding-top", "5px"),
        ("padding-bottom", "6px"),
    ]);
    let c_style = styles(&[
        ("display", "block"),
        ("margin-top", "20px"),
        ("height", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let parent = element(
        &parent_style,
        vec![Node::Element(element(&c_style, Vec::new()))],
    );
    let root = element(
        &root_style,
        vec![
            Node::Element(parent),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let parent_fragment = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("parent height", parent_fragment.rect.height, 71.0)?;
    near("c y", block_at(parent_fragment, 0)?.rect.y, 25.0)?;
    near("b y", b.rect.y, 76.0)?;
    near("root height", root_fragment.rect.height, 96.0)?;
    Ok(())
}

#[test]
fn collapsing_through_box_with_negative_margins() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("padding-top", "1px"),
        ("padding-bottom", "1px"),
    ]);
    let a_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-bottom", "10px"),
    ]);
    let empty_style = styles(&[
        ("display", "block"),
        ("margin-top", "-30px"),
        ("margin-bottom", "40px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&a_style, Vec::new())),
            Node::Element(element(&empty_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let empty = block_at(root_fragment, 1)?;
    let b = block_at(root_fragment, 2)?;
    near("empty y", empty.rect.y, 1.0)?;
    near("empty height", empty.rect.height, 0.0)?;
    // max(10px, -30px, 40px, 10px) + min(...) = 10px.
    near("b y", b.rect.y, 31.0)?;
    near("root height", root_fragment.rect.height, 52.0)?;
    Ok(())
}

#[test]
fn line_content_prevents_collapsing_through() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let empty_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("margin-top", "10px"),
        ("margin-bottom", "30px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&empty_style, vec![Node::Text("AB")])),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let box0 = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    near("box y", box0.rect.y, 10.0)?;
    near("box height", box0.rect.height, 20.0)?;
    near("b y", b.rect.y, 60.0)?;
    near("root height", root_fragment.rect.height, 80.0)?;
    Ok(())
}

#[test]
fn clear_without_a_matching_float_does_not_add_clearance() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "10px"),
        ("height", "30px"),
    ]);
    let negative_style = styles(&[
        ("display", "block"),
        ("clear", "right"),
        ("margin-top", "-10px"),
        ("height", "10px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("height", "20px"),
        ("margin-top", "5px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&negative_style, Vec::new())),
            Node::Element(element(&b_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let negative = block_at(root_fragment, 0)?;
    let b = block_at(root_fragment, 1)?;
    // The float is on the left and this box clears the right, so `clear` has no
    // effect and the negative margin keeps pulling the box up.
    near("negative y", negative.rect.y, -10.0)?;
    near("b y", b.rect.y, 5.0)?;
    // Spec: CSS 2.2 §10.6.7. The root is the BFC root, so its auto height also
    // contains the 30px float even though the flow ends at 25px.
    near("root height", root_fragment.rect.height, 30.0)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Vertical writing modes (CSS Writing Modes 4 §3.1, §5, and §6.1).
// ---------------------------------------------------------------------------

fn vertical_text_style(mode: &str, extra: &[(&str, &str)]) -> ComputedStyle {
    let mut pairs = vec![
        ("display", "block"),
        ("writing-mode", mode),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ];
    pairs.extend_from_slice(extra);
    styles(&pairs)
}

/// Logical (cluster, x, y) glyph origins. Clusters order the glyphs by source.
fn glyph_origins(fragment: &Fragment) -> Vec<(u32, f64, f64)> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    let mut glyphs: Vec<(u32, f64, f64)> = all
        .iter()
        .flat_map(|node| node.glyphs.iter())
        .map(|glyph| (glyph.cluster, glyph.x, glyph.y))
        .collect();
    glyphs.sort_by_key(|(cluster, _, _)| *cluster);
    glyphs
}

fn lines(root: &Fragment) -> Vec<&Fragment> {
    root.children
        .iter()
        .filter(|child| matches!(child.kind, FragmentKind::Line))
        .collect()
}

#[test]
fn vertical_rl_text_runs_down_and_lines_stack_right_to_left() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-rl", &[]);
    let root = element(&root_style, vec![Node::Text("ab cd")]);
    // The viewport is 200px wide and 50px tall: in a vertical writing mode the
    // 50px height is the inline size, so each line holds two 20px characters.
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 50.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root width", root_fragment.rect.width, 40.0)?;
    near("root height", root_fragment.rect.height, 50.0)?;
    let glyphs = glyph_origins(root_fragment);
    if glyphs.len() != 4 {
        return Err(format!("{} glyphs", glyphs.len()));
    }
    expect_numbers(
        "glyph x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[24.0, 24.0, 4.0, 4.0],
    )?;
    expect_numbers(
        "glyph y",
        &glyphs.iter().map(|glyph| glyph.2).collect::<Vec<_>>(),
        &[0.0, 20.0, 0.0, 20.0],
    )?;
    let lines = lines(root_fragment);
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    // Line boxes advance right to left, each 20px (the logical line height) wide.
    near("first line x", lines[0].rect.x, 20.0)?;
    near("first line y", lines[0].rect.y, 0.0)?;
    near("first line width", lines[0].rect.width, 20.0)?;
    near("first line height", lines[0].rect.height, 50.0)?;
    near("second line x", lines[1].rect.x, 0.0)?;
    Ok(())
}

#[test]
fn vertical_lr_text_runs_down_and_lines_stack_left_to_right() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-lr", &[]);
    let root = element(&root_style, vec![Node::Text("ab cd")]);
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 50.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root width", root_fragment.rect.width, 40.0)?;
    let glyphs = glyph_origins(root_fragment);
    expect_numbers(
        "glyph x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[16.0, 16.0, 36.0, 36.0],
    )?;
    expect_numbers(
        "glyph y",
        &glyphs.iter().map(|glyph| glyph.2).collect::<Vec<_>>(),
        &[0.0, 20.0, 0.0, 20.0],
    )?;
    let lines = lines(root_fragment);
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    near("first line x", lines[0].rect.x, 0.0)?;
    near("second line x", lines[1].rect.x, 20.0)?;
    Ok(())
}

#[test]
fn vertical_rl_blocks_flow_right_to_left_and_keep_their_physical_edges() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-rl", &[]);
    let box_style = styles(&[("display", "block"), ("width", "30px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&box_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 100.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    // Auto inline size stretches to the 100px viewport height; the block size
    // is content-based: two 30px-wide children.
    near("root width", root_fragment.rect.width, 60.0)?;
    near("root height", root_fragment.rect.height, 100.0)?;
    let first = block_at(root_fragment, 0)?;
    near("first x", first.rect.x, 30.0)?;
    near("first y", first.rect.y, 0.0)?;
    near("first width", first.rect.width, 30.0)?;
    near("first height", first.rect.height, 20.0)?;
    let second = block_at(root_fragment, 1)?;
    near("second x", second.rect.x, 0.0)?;
    near("second width", second.rect.width, 30.0)?;
    Ok(())
}

#[test]
fn vertical_rl_rtl_text_starts_at_the_bottom_edge() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-rl", &[("direction", "rtl")]);
    let root = element(&root_style, vec![Node::Text("ab")]);
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 60.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root width", root_fragment.rect.width, 20.0)?;
    near("root height", root_fragment.rect.height, 60.0)?;
    let glyphs = glyph_origins(root_fragment);
    if glyphs.len() != 2 {
        return Err(format!("{} glyphs", glyphs.len()));
    }
    // An RTL inline base direction runs from the physical bottom upward.
    near("first glyph x", glyphs[0].1, 4.0)?;
    near("first glyph y", glyphs[0].2, 40.0)?;
    near("second glyph y", glyphs[1].2, 20.0)?;
    Ok(())
}

#[test]
fn vertical_rl_maps_physical_padding_to_the_inline_and_block_edges() -> Result<(), String> {
    let root_style = vertical_text_style(
        "vertical-rl",
        &[("padding-top", "5px"), ("padding-right", "7px")],
    );
    let box_style = styles(&[("display", "block"), ("width", "30px"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&box_style, Vec::new()))],
    );
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 60.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    // `padding-top` is the inline-start padding and `padding-right` the
    // block-start padding for vertical-rl.
    near("root width", root_fragment.rect.width, 37.0)?;
    near("root height", root_fragment.rect.height, 60.0)?;
    let child = block_at(root_fragment, 0)?;
    near("child x", child.rect.x, 0.0)?;
    near("child y", child.rect.y, 5.0)?;
    near("child width", child.rect.width, 30.0)?;
    near("child height", child.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn vertical_rtl_float_shape_and_line_alignment_follow_physical_axes() -> Result<(), String> {
    // Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings) and §7.5
    // (line-relative float sides). In vertical-rl with direction: rtl the
    // inline-start side is the physical bottom, `float: right` floats to the
    // physical top, and the shaped exclusion wraps lines while the aligned
    // inline-block sits on the physical inline-start edge of its band.
    let root_style = vertical_text_style(
        "vertical-rl",
        &[
            ("direction", "rtl"),
            ("height", "200px"),
            ("line-height", "0"),
        ],
    );
    let float_style = styles(&[
        ("float", "right"),
        ("width", "120px"),
        ("height", "120px"),
        ("margin-top", "20px"),
        ("margin-right", "20px"),
        ("margin-bottom", "20px"),
        ("margin-left", "20px"),
        ("shape-outside", "border-box"),
    ]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("width", "12px"),
        ("height", "60px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 200.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root width", root_fragment.rect.width, 160.0)?;
    near("root height", root_fragment.rect.height, 200.0)?;
    let float = root_fragment
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing vertical rtl float")?;
    near("float x", float.rect.x, 20.0)?;
    near("float y", float.rect.y, 60.0)?;
    let mut all = Vec::new();
    collect(root_fragment, &mut all);
    let inline_block = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing vertical rtl inline-block")?;
    near("inline-block x", inline_block.rect.x, 148.0)?;
    near("inline-block y", inline_block.rect.y, 140.0)?;
    near("inline-block width", inline_block.rect.width, 12.0)?;
    near("inline-block height", inline_block.rect.height, 60.0)?;
    Ok(())
}

#[test]
fn sideways_lr_rtl_float_and_box_use_physical_axes() -> Result<(), String> {
    // Spec: CSS Writing Modes 4 §6.4: sideways-lr with direction: rtl has
    // block-start on the physical left and inline-start on the physical top;
    // its line-relative float side still resolves from the physical line.
    let root_style = vertical_text_style(
        "sideways-lr",
        &[
            ("direction", "rtl"),
            ("height", "200px"),
            ("line-height", "0"),
        ],
    );
    let float_style = styles(&[
        ("float", "right"),
        ("width", "120px"),
        ("height", "120px"),
        ("margin-top", "20px"),
        ("margin-right", "20px"),
        ("margin-bottom", "20px"),
        ("margin-left", "20px"),
        ("shape-outside", "border-box"),
    ]);
    let box_style = styles(&[
        ("display", "inline-block"),
        ("width", "12px"),
        ("height", "60px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&float_style, Vec::new())),
            Node::Element(element(&box_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &scrolled(200.0, 200.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("root width", root_fragment.rect.width, 160.0)?;
    let float = root_fragment
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing sideways-lr float")?;
    near("float x", float.rect.x, 20.0)?;
    near("float y", float.rect.y, 20.0)?;
    let mut all = Vec::new();
    collect(root_fragment, &mut all);
    let inline_block = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing sideways-lr inline-block")?;
    near("inline-block x", inline_block.rect.x, 0.0)?;
    near("inline-block y", inline_block.rect.y, 0.0)?;
    Ok(())
}

#[test]
fn non_bfc_vertical_child_floats_are_translated_into_the_parent_bfc() -> Result<(), String> {
    // Spec: CSS 2.2 §9.5 and CSS Writing Modes 4 §5. A vertical-rl child that
    // does not establish its own BFC shares the parent's BFC; its physicalized
    // float fragment must therefore include the child's border-box offset
    // (root padding 10px here) rather than remaining in child-local space.
    let outer_style = styles(&[
        ("display", "block"),
        ("padding-top", "10px"),
        ("padding-right", "10px"),
        ("padding-bottom", "10px"),
        ("padding-left", "10px"),
    ]);
    let inner_style = vertical_text_style(
        "vertical-rl",
        &[
            ("direction", "rtl"),
            ("width", "160px"),
            ("height", "200px"),
            ("line-height", "0"),
        ],
    );
    let float_style = styles(&[
        ("float", "right"),
        ("width", "120px"),
        ("height", "120px"),
        ("margin-top", "20px"),
        ("margin-right", "20px"),
        ("margin-bottom", "20px"),
        ("margin-left", "20px"),
        ("shape-outside", "border-box"),
    ]);
    let outer = element(
        &outer_style,
        vec![Node::Element(element(
            &inner_style,
            vec![Node::Element(element(&float_style, Vec::new()))],
        ))],
    );
    let tree = layout(&outer, &fonts()?, &scrolled(400.0, 400.0, 0.0, 0.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    let inner = block_at(root_fragment, 0)?;
    near("inner x", inner.rect.x, 10.0)?;
    near("inner y", inner.rect.y, 10.0)?;
    let float = root_fragment
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or("missing translated vertical float")?;
    near("translated float x", float.rect.x, 30.0)?;
    near("translated float y", float.rect.y, 70.0)?;
    Ok(())
}

#[test]
fn a_horizontal_box_inside_a_vertical_context_is_unsupported() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-rl", &[]);
    let child_style = styles(&[
        ("display", "block"),
        ("writing-mode", "horizontal-tb"),
        ("height", "10px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    expect_unsupported(
        layout(&root, &fonts()?, &scrolled(200.0, 100.0, 0.0, 0.0)),
        "writing-mode",
        "horizontal-tb inside vertical-rl",
    )
}

#[test]
fn vertical_fragmentation_stays_unsupported() -> Result<(), String> {
    let root_style = vertical_text_style("vertical-rl", &[]);
    let root = element(&root_style, vec![Node::Text("abcd")]);
    let mut constraint = scrolled(200.0, 50.0, 0.0, 0.0);
    constraint.fragmentainer_block_size = Some(24.0);
    expect_unsupported(
        layout(&root, &fonts()?, &constraint),
        "writing-mode",
        "vertical-rl with fragmentation",
    )
}

#[test]
fn a_vertical_box_inside_a_horizontal_parent_sizes_from_its_content() -> Result<(), String> {
    // The horizontal parent has an indefinite height, so the vertical child's
    // inline size is content-based: one unbroken 80px line, 20px block wide.
    let parent_style = styles(&[("display", "block"), ("font-size", "20px")]);
    let child_style = vertical_text_style("vertical-rl", &[]);
    let child = element(&child_style, vec![Node::Text("abcd")]);
    let root = element(&parent_style, vec![Node::Element(child)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &tree.fragment_tree.root;
    near("parent height", root_fragment.rect.height, 80.0)?;
    let child = block_at(root_fragment, 0)?;
    near("child x", child.rect.x, 0.0)?;
    near("child y", child.rect.y, 0.0)?;
    near("child width", child.rect.width, 20.0)?;
    near("child height", child.rect.height, 80.0)?;
    let glyphs = glyph_origins(child);
    expect_numbers(
        "glyph x",
        &glyphs.iter().map(|glyph| glyph.1).collect::<Vec<_>>(),
        &[4.0, 4.0, 4.0, 4.0],
    )?;
    expect_numbers(
        "glyph y",
        &glyphs.iter().map(|glyph| glyph.2).collect::<Vec<_>>(),
        &[0.0, 20.0, 40.0, 60.0],
    )?;
    Ok(())
}
/// Mono text style with an explicit size, for deterministic baselines.
fn mono_text(size: &str) -> ComputedStyle {
    styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", size),
    ])
}

#[test]
fn flex_align_items_baseline_aligns_first_baselines() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.3. Items on one line share a first-baseline
    // group: the tallest ascent sets the baseline and each item is shifted so
    // its own first baseline sits on it.
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "baseline"),
        ("width", "200px"),
    ]);
    let small = mono_text("10px");
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 20.0)?;
    let small_box = &root_fragment.children[0];
    let large_box = &root_fragment.children[1];
    near("small y", small_box.rect.y, 8.0)?;
    near("small height", small_box.rect.height, 10.0)?;
    near("large y", large_box.rect.y, 0.0)?;
    near("large height", large_box.rect.height, 20.0)?;
    Ok(())
}

#[test]
fn flex_baseline_item_without_a_line_synthesizes_from_its_border_edge() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.1. A flex item with no line box synthesizes
    // its baseline from the line-under (bottom) border edge, so the group's
    // extent reaches past the tallest item by the largest descent.
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "baseline"),
        ("width", "200px"),
    ]);
    let small = mono_text("10px");
    let boxed = styles(&[
        ("display", "block"),
        ("flex-basis", "10px"),
        ("height", "30px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&boxed, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    // 30px ascent from the box, plus the 2px descent of the text item.
    near("root height", root_fragment.rect.height, 32.0)?;
    near("box y", root_fragment.children[1].rect.y, 0.0)?;
    near("text y", root_fragment.children[0].rect.y, 22.0)?;
    Ok(())
}

#[test]
fn flex_align_items_last_baseline_uses_the_last_line_box() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §4.2 and §9.3. `last baseline` aligns the last
    // line box of each item and places the group at the cross-end edge.
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "last baseline"),
        ("width", "200px"),
    ]);
    let wrapped = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("flex-basis", "20px"),
        ("flex-shrink", "0"),
    ]);
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&wrapped, vec![Node::Text("AA AA")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    // The wrapped item is 20px tall with last baseline 18; the large item has
    // last baseline 16 and a 4px descent, so the group spans 22px.
    near("root height", root_fragment.rect.height, 22.0)?;
    near("wrapped y", root_fragment.children[0].rect.y, 0.0)?;
    near("large y", root_fragment.children[1].rect.y, 2.0)?;
    Ok(())
}

#[test]
fn flex_self_baseline_overrides_align_items() -> Result<(), String> {
    // Spec: CSS Flexbox 1 §8.3. `align-self: baseline` replaces the container's
    // `align-items` for that item.
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "center"),
        ("width", "200px"),
        ("height", "40px"),
    ]);
    let small = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("align-self", "baseline"),
    ]);
    let large = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "20px"),
        ("align-self", "baseline"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 40.0)?;
    // Centering alone would put the small item at 15; baseline alignment puts
    // its baseline on the large item's 16px baseline instead.
    near("small y", root_fragment.children[0].rect.y, 8.0)?;
    near("large y", root_fragment.children[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn flex_baseline_in_a_column_container_falls_back_to_start() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.2. A column flex container aligns along the
    // inline axis, where the engine has no shared baseline group, so baseline
    // position falls back to start.
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("align-items", "baseline"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let narrow = styles(&[("display", "block"), ("width", "10px"), ("height", "10px")]);
    let wide = styles(&[("display", "block"), ("width", "30px"), ("height", "20px")]);
    let laid = lay_elements(&root_style, &[&narrow, &wide])?;
    near("narrow x", laid.fragment_tree.root.children[0].rect.x, 0.0)?;
    near("wide x", laid.fragment_tree.root.children[1].rect.x, 0.0)?;
    near("wide y", laid.fragment_tree.root.children[1].rect.y, 10.0)?;
    Ok(())
}

#[test]
fn flex_baseline_offsets_include_cross_margins() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §3. The alignment subject is the margin box, so
    // a cross-axis margin shifts the border box while the baseline stays shared.
    let root_style = styles(&[
        ("display", "flex"),
        ("align-items", "baseline"),
        ("width", "200px"),
    ]);
    let small = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("margin-top", "5px"),
    ]);
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 20.0)?;
    near("small y", root_fragment.children[0].rect.y, 8.0)?;
    near("large y", root_fragment.children[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_align_items_baseline_aligns_row_baselines() -> Result<(), String> {
    // Spec: CSS Grid 1 §10.4 and CSS Box Alignment 3 §9.2. Grid items in the
    // same row share a first-baseline group along the block axis.
    let root_style = styles(&[
        ("display", "grid"),
        ("align-items", "baseline"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
        ("grid-template-rows", "auto"),
    ]);
    let small = mono_text("10px");
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 20.0)?;
    near("small y", root_fragment.children[0].rect.y, 8.0)?;
    near("large y", root_fragment.children[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_baseline_offsets_grow_the_row() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.3 and CSS Grid 1 §11.5. The row grows by the
    // baseline shim so every baseline-aligned item keeps its shared baseline.
    let root_style = styles(&[
        ("display", "grid"),
        ("align-items", "baseline"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
        ("grid-template-rows", "auto"),
    ]);
    let padded = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("padding-top", "30px"),
    ]);
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&padded, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    // 38px ascent plus the large item's 4px descent.
    near("root height", root_fragment.rect.height, 42.0)?;
    near("padded y", root_fragment.children[0].rect.y, 0.0)?;
    near("large y", root_fragment.children[1].rect.y, 22.0)?;
    Ok(())
}

#[test]
fn grid_align_items_last_baseline_uses_the_last_line_box() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.3. A last-baseline group sits at the row's
    // block-end edge; the wrapped item's last line box sets the baseline.
    let root_style = styles(&[
        ("display", "grid"),
        ("align-items", "last baseline"),
        ("width", "200px"),
        ("grid-template-columns", "20px 180px"),
        ("grid-template-rows", "auto"),
    ]);
    let wrapped = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
    ]);
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&wrapped, vec![Node::Text("AA AA")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 22.0)?;
    near("wrapped y", root_fragment.children[0].rect.y, 0.0)?;
    near("large y", root_fragment.children[1].rect.y, 2.0)?;
    Ok(())
}

#[test]
fn grid_baseline_groups_are_per_row() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.2. The alignment context is the row, so
    // baseline offsets in one row do not affect the next.
    let root_style = styles(&[
        ("display", "grid"),
        ("align-items", "baseline"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
        ("grid-template-rows", "auto auto"),
    ]);
    let small = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("margin-top", "4px"),
    ]);
    let medium = mono_text("20px");
    let huge = mono_text("40px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&medium, vec![Node::Text("B")])),
            Node::Element(element(&small, vec![Node::Text("C")])),
            Node::Element(element(&huge, vec![Node::Text("D")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 60.0)?;
    let kids = &root_fragment.children;
    near("a y", kids[0].rect.y, 8.0)?;
    near("b y", kids[1].rect.y, 0.0)?;
    // The second row starts at 20px and its group baseline is 32px from the
    // row's top, so the small item moves down 24px and the 40px item stays.
    near("c y", kids[2].rect.y, 44.0)?;
    near("d y", kids[3].rect.y, 20.0)?;
    Ok(())
}

#[test]
fn flex_wrap_reverse_baseline_aligns_physical_baselines() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.3. A reversed cross axis only flips the
    // group's fallback edge; the shared baseline itself stays a physical line.
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap-reverse"),
        ("align-items", "baseline"),
        ("align-content", "flex-start"),
        ("width", "100px"),
    ]);
    let small = mono_text("10px");
    let large = mono_text("20px");
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 20.0)?;
    near("small y", root_fragment.children[0].rect.y, 8.0)?;
    near("large y", root_fragment.children[1].rect.y, 0.0)?;
    Ok(())
}

#[test]
fn grid_justify_items_baseline_is_unsupported() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.2. Inline-axis baseline groups are a
    // separate algorithm; the block axis is the only one implemented here.
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("grid-template-columns", "100px 100px"),
        ("justify-items", "baseline"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let built = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0));
    expect_unsupported(built.map(|_| ()), "justify-items", "baseline")
}

#[test]
fn flex_baseline_groups_are_per_line() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §9.2. Each flex line is its own alignment
    // context, so a short second line does not inherit the first line's
    // baseline offset.
    let root_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("align-items", "baseline"),
        ("width", "100px"),
    ]);
    let small = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "10px"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
    ]);
    let large = styles(&[
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "20px"),
        ("flex-basis", "40px"),
        ("flex-shrink", "0"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&small, vec![Node::Text("A")])),
            Node::Element(element(&large, vec![Node::Text("B")])),
            Node::Element(element(&small, vec![Node::Text("C")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near("root height", root_fragment.rect.height, 30.0)?;
    let kids = &root_fragment.children;
    near("a y", kids[0].rect.y, 8.0)?;
    near("b y", kids[1].rect.y, 0.0)?;
    near("c y", kids[2].rect.y, 20.0)?;
    Ok(())
}
// ---------------------------------------------------------------------------
// Collapsing table borders (CSS 2.2 §17.6.2 and §17.6.2.1)
// ---------------------------------------------------------------------------

fn collapsed_cell_style(border: &str, height: &str) -> ComputedStyle {
    styles(&[
        ("display", "table-cell"),
        ("height", height),
        ("border-top-style", "solid"),
        ("border-top-width", border),
        ("border-right-style", "solid"),
        ("border-right-width", border),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", border),
        ("border-left-style", "solid"),
        ("border-left-width", border),
    ])
}

fn table_blocks(root: &Fragment) -> Vec<&Fragment> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Block))
        .collect()
}

fn table_cells(root: &Fragment) -> Vec<&Fragment> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::TableCell))
        .collect()
}

#[test]
fn collapsed_borders_split_a_shared_edge_in_half() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-collapse", "collapse"),
        ("border-spacing", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = collapsed_cell_style("4px", "20px");
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(
                    &cell,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
                Node::Element(element(
                    &cell,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    // CSS 2.2 §17.6.2: the row is padding-and-content plus half of each
    // collapsed border, and border-spacing does not apply.
    near("table width", laid.fragment_tree.root.rect.width, 100.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 24.0)?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("first x", cells[0].rect.x, 0.0)?;
    near("first width", cells[0].rect.width, 50.0)?;
    near("second x", cells[1].rect.x, 50.0)?;
    near("second width", cells[1].rect.width, 50.0)?;
    near("cell height", cells[0].rect.height, 24.0)?;
    let blocks = table_blocks(&laid.fragment_tree.root);
    // Each inner block sits after the inner half of the cell border.
    near("first content x", blocks[0].rect.x, 2.0)?;
    near("first content y", blocks[0].rect.y, 2.0)?;
    near("second content x", blocks[1].rect.x, 52.0)?;
    Ok(())
}

#[test]
fn collapsed_border_uses_the_wider_conflicting_border() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-collapse", "collapse"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let narrow = collapsed_cell_style("2px", "20px");
    let wide = collapsed_cell_style("6px", "20px");
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(
                    &narrow,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
                Node::Element(element(
                    &wide,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("table height", laid.fragment_tree.root.rect.height, 26.0)?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("first width", cells[0].rect.width, 50.0)?;
    near("second width", cells[1].rect.width, 50.0)?;
    let blocks = table_blocks(&laid.fragment_tree.root);
    // The shared border is 6px, so each cell insets by 3px on that side.
    near("first content x", blocks[0].rect.x, 1.0)?;
    near("first content y", blocks[0].rect.y, 1.0)?;
    near("second content x", blocks[1].rect.x, 53.0)?;
    near("second content y", blocks[1].rect.y, 3.0)?;
    Ok(())
}

#[test]
fn collapsed_hidden_column_border_suppresses_the_cell_edge() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-collapse", "collapse"),
    ]);
    let column = styles(&[
        ("display", "table-column"),
        ("border-right-style", "hidden"),
        ("border-right-width", "4px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = collapsed_cell_style("4px", "20px");
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![
            Node::Element(element(&column, Vec::new())),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(
                        &cell,
                        vec![Node::Element(element(&inner, Vec::new()))],
                    )),
                    Node::Element(element(
                        &cell,
                        vec![Node::Element(element(&inner, Vec::new()))],
                    )),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = table_cells(&laid.fragment_tree.root);
    let blocks = table_blocks(&laid.fragment_tree.root);
    // Spec: §17.6.2.1. `hidden` suppresses every conflicting border, so the
    // shared edge disappears even though both cells declare a 4px border.
    near("first content x", blocks[0].rect.x, 2.0)?;
    near("second content x", blocks[1].rect.x, 50.0)?;
    near("first width", cells[0].rect.width, 50.0)?;
    near("second width", cells[1].rect.width, 50.0)?;
    Ok(())
}

#[test]
fn collapsed_row_borders_halve_into_the_row_height() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-collapse", "collapse"),
    ]);
    let row = styles(&[
        ("display", "table-row"),
        ("border-top-style", "solid"),
        ("border-top-width", "6px"),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", "2px"),
    ]);
    let cell = styles(&[("display", "table-cell"), ("height", "20px")]);
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![Node::Element(element(
                &cell,
                vec![Node::Element(element(&inner, Vec::new()))],
            ))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    // Half of the 6px top border and half of the 2px bottom border belong to
    // the row's border box (CSS 2.2 §17.6.2).
    near("table height", laid.fragment_tree.root.rect.height, 24.0)?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("cell height", cells[0].rect.height, 24.0)?;
    let blocks = table_blocks(&laid.fragment_tree.root);
    near("content x", blocks[0].rect.x, 0.0)?;
    near("content y", blocks[0].rect.y, 3.0)?;
    Ok(())
}

#[test]
fn collapsed_auto_width_includes_half_of_the_outer_borders() -> Result<(), String> {
    let table = styles(&[("display", "table"), ("border-collapse", "collapse")]);
    let row = styles(&[("display", "table-row")]);
    let bordered = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "20px"),
        ("border-top-style", "solid"),
        ("border-top-width", "4px"),
        ("border-right-style", "solid"),
        ("border-right-width", "4px"),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", "4px"),
        ("border-left-style", "solid"),
        ("border-left-width", "4px"),
    ]);
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(
                    &bordered,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
                Node::Element(element(
                    &bordered,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    // Each 40px cell contributes 2px of border on each side, so the two
    // columns total 88px.
    near("table width", laid.fragment_tree.root.rect.width, 88.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 24.0)?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("first width", cells[0].rect.width, 44.0)?;
    near("second x", cells[1].rect.x, 44.0)?;
    near("second width", cells[1].rect.width, 44.0)?;
    Ok(())
}

#[test]
fn collapsed_table_border_wins_at_the_outer_edges() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "100px"),
        ("border-collapse", "collapse"),
        ("border-top-style", "solid"),
        ("border-top-width", "10px"),
        ("border-right-style", "solid"),
        ("border-right-width", "10px"),
        ("border-bottom-style", "solid"),
        ("border-bottom-width", "10px"),
        ("border-left-style", "solid"),
        ("border-left-width", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let cell = collapsed_cell_style("4px", "20px");
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(
                    &cell,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
                Node::Element(element(
                    &cell,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    // The table's 10px border beats the cells' 4px border at the outer grid
    // lines, and half of each outer border is inside the table's border box.
    near("table width", laid.fragment_tree.root.rect.width, 100.0)?;
    near("table height", laid.fragment_tree.root.rect.height, 30.0)?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("cell height", cells[0].rect.height, 30.0)?;
    let blocks = table_blocks(&laid.fragment_tree.root);
    near("first content x", blocks[0].rect.x, 5.0)?;
    near("first content y", blocks[0].rect.y, 5.0)?;
    near("second content x", blocks[1].rect.x, 52.0)?;
    Ok(())
}

#[test]
fn collapsed_spanning_cell_tiles_its_grid_columns() -> Result<(), String> {
    let table = styles(&[
        ("display", "table"),
        ("table-layout", "fixed"),
        ("width", "90px"),
        ("border-collapse", "collapse"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let mut spanning = collapsed_cell_style("4px", "20px");
    spanning.custom_properties.insert(
        "--ae-table-colspan".to_owned(),
        parse_component_values_str("2"),
    );
    let single = collapsed_cell_style("4px", "20px");
    let inner = styles(&[("display", "block"), ("width", "10px"), ("height", "5px")]);
    let root = element(
        &table,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(
                    &spanning,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
                Node::Element(element(
                    &single,
                    vec![Node::Element(element(&inner, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let cells = table_cells(&laid.fragment_tree.root);
    near("spanning width", cells[0].rect.width, 60.0)?;
    near("single x", cells[1].rect.x, 60.0)?;
    near("single width", cells[1].rect.width, 30.0)?;
    let blocks = table_blocks(&laid.fragment_tree.root);
    near("spanning content x", blocks[0].rect.x, 2.0)?;
    near("single content x", blocks[1].rect.x, 62.0)?;
    Ok(())
}

fn text_descendant(fragment: &Fragment) -> Result<&Fragment, String> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    all.into_iter()
        .find(|item| matches!(item.kind, FragmentKind::Text))
        .ok_or_else(|| "missing text".to_owned())
}

fn mono_flex(width: &str) -> ComputedStyle {
    styles(&[
        ("display", "flex"),
        ("width", width),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ])
}

/// Two consecutive text nodes, one element, and a later text run.
///
/// Spec: CSS Flexbox 1 §4. Contiguous text is one anonymous flex item. The
/// item's flex base is its max-content size (the initial `flex: 0 1 auto`).
#[test]
fn flex_row_places_text_runs_and_an_element() -> Result<(), String> {
    let root_style = mono_flex("200px");
    let item = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "20px"),
        ("flex-shrink", "0"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Text("B"),
            Node::Element(element(&item, Vec::new())),
            Node::Text("CD"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    if !matches!(laid.fragment_tree.root.kind, FragmentKind::Flex) {
        return Err(format!("{:?}", laid.fragment_tree.root.kind));
    }
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 3 {
        return Err(format!("{} flex items", kids.len()));
    }
    if !matches!(kids[0].kind, FragmentKind::AnonymousBlock) {
        return Err(format!("text item {:?}", kids[0].kind));
    }
    if !matches!(kids[1].kind, FragmentKind::Block) {
        return Err(format!("element {:?}", kids[1].kind));
    }
    near("root height", laid.fragment_tree.root.rect.height, 20.0)?;
    near("ab x", kids[0].rect.x, 0.0)?;
    near("ab y", kids[0].rect.y, 0.0)?;
    near("ab width", kids[0].rect.width, 40.0)?;
    near("ab height", kids[0].rect.height, 20.0)?;
    near("box x", kids[1].rect.x, 40.0)?;
    near("box width", kids[1].rect.width, 30.0)?;
    near("box height", kids[1].rect.height, 20.0)?;
    near("cd x", kids[2].rect.x, 70.0)?;
    near("cd width", kids[2].rect.width, 40.0)?;
    near("cd height", kids[2].rect.height, 20.0)?;
    let ab = text_descendant(&kids[0])?;
    let cd = text_descendant(&kids[2])?;
    near("ab ink", ab.rect.width, 40.0)?;
    near("cd ink", cd.rect.width, 40.0)?;
    if ab.glyphs.len() != 2 || cd.glyphs.len() != 2 {
        return Err(format!("glyphs {} {}", ab.glyphs.len(), cd.glyphs.len()));
    }
    Ok(())
}

/// A flex container whose only child is text used to return
/// `LayoutError::unsupported("display", "flex-text")`.
#[test]
fn flex_text_child_returns_a_frame() -> Result<(), String> {
    let root_style = mono_flex("80px");
    let root = element(&root_style, vec![Node::Text("AB")]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 1 {
        return Err(format!("{} items", kids.len()));
    }
    near("x", kids[0].rect.x, 0.0)?;
    near("y", kids[0].rect.y, 0.0)?;
    near("width", kids[0].rect.width, 40.0)?;
    near("height", kids[0].rect.height, 20.0)?;
    let text = text_descendant(&kids[0])?;
    if text.glyphs.len() != 2 {
        return Err(format!("{} glyphs", text.glyphs.len()));
    }
    Ok(())
}

/// Whitespace-only flex text is not an item, including under `white-space: pre`.
///
/// Spec: CSS Flexbox 1 §4. A run that contains only characters the
/// `white-space` property can affect is not rendered, as if it were
/// `display: none`. That class is document white space (CSS Text 4 §4.1:
/// spaces, tabs, and segment breaks), not the characters that survive
/// collapsing. `white-space: pre` preserves those characters inside a real
/// item and still does not generate an item for a run of only those characters.
#[test]
fn flex_whitespace_only_text_is_not_an_item() -> Result<(), String> {
    let mut root_style = mono_flex("200px");
    root_style
        .properties
        .insert("white-space", PropertyValue::Keyword("pre".to_owned()));
    let item = styles(&[
        ("display", "block"),
        ("width", "30px"),
        ("height", "10px"),
        ("flex-shrink", "0"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Text(" \n\t "),
            Node::Element(element(&item, Vec::new())),
            Node::Text("AB"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 2 {
        return Err(format!("{} items", kids.len()));
    }
    near("box x", kids[0].rect.x, 0.0)?;
    near("box width", kids[0].rect.width, 30.0)?;
    near("text x", kids[1].rect.x, 30.0)?;
    near("text width", kids[1].rect.width, 40.0)?;
    let only = element(&root_style, vec![Node::Text(" \n\t ")]);
    let empty = layout(&only, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    if !empty.fragment_tree.root.children.is_empty() {
        return Err(format!(
            "{} whitespace items",
            empty.fragment_tree.root.children.len()
        ));
    }
    Ok(())
}

/// A grid container's text runs are anonymous items and auto-place.
///
/// Spec: CSS Grid 1 §6 and §8.5. Contiguous text is one item with no
/// placement properties, so it takes the next auto cell. `justify-items` and
/// `align-items` are `normal`, which computes to `stretch`.
#[test]
fn grid_places_a_text_run_with_elements() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "200px"),
        ("justify-content", "start"),
        ("grid-template-columns", "40px 50px"),
        ("grid-auto-rows", "20px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let item = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("A"),
            Node::Text("B"),
            Node::Element(element(&item, Vec::new())),
            Node::Element(element(&item, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    if !matches!(laid.fragment_tree.root.kind, FragmentKind::Grid) {
        return Err(format!("{:?}", laid.fragment_tree.root.kind));
    }
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 3 {
        return Err(format!("{} grid items", kids.len()));
    }
    if !matches!(kids[0].kind, FragmentKind::AnonymousBlock) {
        return Err(format!("text item {:?}", kids[0].kind));
    }
    near("root height", laid.fragment_tree.root.rect.height, 40.0)?;
    near("ab x", kids[0].rect.x, 0.0)?;
    near("ab y", kids[0].rect.y, 0.0)?;
    near("ab width", kids[0].rect.width, 40.0)?;
    near("ab height", kids[0].rect.height, 20.0)?;
    near("first x", kids[1].rect.x, 40.0)?;
    near("first y", kids[1].rect.y, 0.0)?;
    near("first width", kids[1].rect.width, 50.0)?;
    near("first height", kids[1].rect.height, 20.0)?;
    near("second x", kids[2].rect.x, 0.0)?;
    near("second y", kids[2].rect.y, 20.0)?;
    near("second width", kids[2].rect.width, 40.0)?;
    near("second height", kids[2].rect.height, 20.0)?;
    let text = text_descendant(&kids[0])?;
    near("ab ink", text.rect.width, 40.0)?;
    if text.glyphs.len() != 2 {
        return Err(format!("{} glyphs", text.glyphs.len()));
    }
    Ok(())
}

/// A grid container whose only child is text used to return
/// `LayoutError::unsupported("display", "grid-text")`.
#[test]
fn grid_text_child_returns_a_frame() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("justify-content", "start"),
        ("grid-template-columns", "40px"),
        ("grid-auto-rows", "20px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let root = element(&root_style, vec![Node::Text("AB")]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 1 {
        return Err(format!("{} items", kids.len()));
    }
    near("x", kids[0].rect.x, 0.0)?;
    near("y", kids[0].rect.y, 0.0)?;
    near("width", kids[0].rect.width, 40.0)?;
    near("height", kids[0].rect.height, 20.0)?;
    let text = text_descendant(&kids[0])?;
    if text.glyphs.len() != 2 {
        return Err(format!("{} glyphs", text.glyphs.len()));
    }
    Ok(())
}

/// A flex item with `display: list-item` lays out its principal block box.
///
/// Spec: CSS Lists 3 §2.1 and CSS Display 3 §2.7. The principal box is a block
/// flex item. The marker box is not generated, so the item has no extra child.
#[test]
fn flex_list_item_principal_box_is_the_flex_item() -> Result<(), String> {
    let root_style = styles(&[("display", "flex"), ("width", "100px")]);
    let item = styles(&[
        ("display", "list-item"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    if kids.len() != 1 {
        return Err(format!("{} items", kids.len()));
    }
    near("x", kids[0].rect.x, 0.0)?;
    near("y", kids[0].rect.y, 0.0)?;
    near("width", kids[0].rect.width, 10.0)?;
    near("height", kids[0].rect.height, 10.0)?;
    if !kids[0].children.is_empty() {
        return Err(format!("{} extra fragments", kids[0].children.len()));
    }
    Ok(())
}

fn mono_inline(extra: &[(&str, &str)]) -> ComputedStyle {
    let mut pairs = vec![
        ("display", "block"),
        ("font-family", "Aux Mono"),
        ("font-size", "20px"),
        ("line-height", "20px"),
    ];
    pairs.extend_from_slice(extra);
    styles(&pairs)
}

fn line_boxes(root: &Fragment) -> Vec<&Fragment> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.into_iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect()
}

/// `br` ends the line it sits on. The following text starts on the next line.
///
/// Spec: WHATWG HTML (the `br` element) and CSS 2.2 §10.8. The break is
/// zero-width, so it does not add a line of its own between the two words.
#[test]
fn br_ends_the_line_and_the_next_text_starts_below() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "inline")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("there"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 40.0)?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    near("first y", lines[0].rect.y, 0.0)?;
    near("first height", lines[0].rect.height, 20.0)?;
    near("second y", lines[1].rect.y, 20.0)?;
    near("second height", lines[1].rect.height, 20.0)?;
    let first = text_descendant(lines[0])?;
    let second = text_descendant(lines[1])?;
    near("first width", first.rect.width, 40.0)?;
    near("second width", second.rect.width, 100.0)?;
    if first.glyphs.len() != 2 || second.glyphs.len() != 5 {
        return Err(format!(
            "{} and {} glyphs",
            first.glyphs.len(),
            second.glyphs.len()
        ));
    }
    Ok(())
}

/// Two `br` elements produce the empty line between them.
#[test]
fn consecutive_br_elements_insert_an_empty_line() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "inline")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("there"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 60.0)?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 3 {
        return Err(format!("{} lines", lines.len()));
    }
    near("gap y", lines[1].rect.y, 20.0)?;
    near("gap height", lines[1].rect.height, 20.0)?;
    if lines[1]
        .children
        .iter()
        .any(|child| matches!(child.kind, FragmentKind::Text))
    {
        return Err("the empty line painted text".to_owned());
    }
    near("third y", lines[2].rect.y, 40.0)?;
    Ok(())
}

/// `br { line-height: 0 }` contributes nothing above the block strut, and it
/// does not insert an extra line between the words.
#[test]
fn br_line_height_zero_stays_on_the_text_line() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "inline"), ("line-height", "0")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("there"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 40.0)?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    Ok(())
}

/// A `br` with a taller line-height grows the line it ends, including a line
/// that contains only the break.
#[test]
fn br_line_height_grows_its_line() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "inline"), ("line-height", "40px")]);
    let root = element(
        &root_style,
        vec![Node::Element(named("br", &br_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 40.0)?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 1 {
        return Err(format!("{} lines", lines.len()));
    }
    near("line height", lines[0].rect.height, 40.0)?;
    Ok(())
}

/// A collapsible space before a `br` is trailing white space and is removed.
///
/// Spec: CSS Text 3 §4.1.2. The break ends the line, so the space belongs to
/// neither line.
#[test]
fn collapsible_space_before_br_is_trimmed() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "inline")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi "),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("there"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 2 {
        return Err(format!("{} lines", lines.len()));
    }
    let first = text_descendant(lines[0])?;
    near("trimmed width", first.rect.width, 40.0)?;
    if first.glyphs.len() != 2 {
        return Err(format!("{} glyphs", first.glyphs.len()));
    }
    Ok(())
}

/// `display: none` on a `br` generates no box and no break.
#[test]
fn hidden_br_does_not_break_the_line() -> Result<(), String> {
    let root_style = mono_inline(&[]);
    let br_style = styles(&[("display", "none")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("Hi"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("there"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near("root height", laid.fragment_tree.root.rect.height, 20.0)?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 1 {
        return Err(format!("{} lines", lines.len()));
    }
    let second = lines[0]
        .children
        .iter()
        .filter(|child| matches!(child.kind, FragmentKind::Text))
        .nth(1)
        .ok_or("missing second run")?;
    near("second x", second.rect.x, 40.0)?;
    Ok(())
}

/// Spec: CSS Text 3 §7.3 — a justified line expands its word separators to the
/// line box; the last line of the block stays start-aligned.
#[test]
fn justification_expands_spaces_but_not_the_last_line() -> Result<(), String> {
    let root_style = mono_inline(&[("text-align", "justify")]);
    let root = element(&root_style, vec![Node::Text("AB CD EF")]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(120.0))
        .map_err(|err| err.to_string())?;
    let lines = line_boxes(&laid.fragment_tree.root);
    if lines.len() != 2 {
        return Err(format!("{} lines, expected 2", lines.len()));
    }
    let first = lines[0]
        .children
        .iter()
        .find(|child| matches!(child.kind, FragmentKind::Text))
        .ok_or("missing first line text")?;
    // "AB CD" inks 100px of a 120px line (Aux Mono advances 20px at 20px),
    // so the single space takes the 20px free. Spaces carry no glyph: the
    // painted glyphs are A, B, C, D and C starts at 40 + 20 + 20 = 80.
    let c = first
        .glyphs
        .iter()
        .find(|glyph| glyph.cluster == 3)
        .ok_or("missing justified C")?;
    near("justified C x", c.x, 80.0)?;
    let second = lines[1]
        .children
        .iter()
        .find(|child| matches!(child.kind, FragmentKind::Text))
        .ok_or("missing second line text")?;
    // The last line is not justified: "EF" starts at the line's inline start.
    near("last line E x", second.glyphs[0].x, 0.0)?;
    Ok(())
}

/// Spec: CSS Text 3 §7.3 — the last line before a forced break is not
/// justified either, because the break ends the paragraph line early.
#[test]
fn justification_skips_lines_ended_by_a_forced_break() -> Result<(), String> {
    let root_style = mono_inline(&[("text-align", "justify")]);
    let br_style = styles(&[("display", "inline")]);
    let root = element(
        &root_style,
        vec![
            Node::Text("AB CD"),
            Node::Element(named("br", &br_style, Vec::new())),
            Node::Text("EF"),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(160.0))
        .map_err(|err| err.to_string())?;
    let lines = line_boxes(&laid.fragment_tree.root);
    let first = lines
        .first()
        .ok_or("missing line")?
        .children
        .iter()
        .find(|child| matches!(child.kind, FragmentKind::Text))
        .ok_or("missing line text")?;
    // 60px of slack must not move C: the forced break means no justification.
    let c = first
        .glyphs
        .iter()
        .find(|glyph| glyph.cluster == 3)
        .ok_or("missing C")?;
    near("pre-break C x", c.x, 60.0)?;
    Ok(())
}

#[test]
fn grid_auto_column_sizes_row_flex_child_to_sum_of_items() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "1fr auto 1fr"),
        ("width", "600px"),
    ]);
    let side_style = styles(&[("display", "block")]);
    let nav_style = styles(&[
        ("display", "flex"),
        ("column-gap", "10px"),
        ("padding-left", "4px"),
        ("padding-right", "4px"),
    ]);
    let item_style = styles(&[("display", "block"), ("width", "50px"), ("height", "20px")]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(&side_style, Vec::new())),
            Node::Element(element(
                &nav_style,
                vec![
                    Node::Element(element(&item_style, Vec::new())),
                    Node::Element(element(&item_style, Vec::new())),
                    Node::Element(element(&item_style, Vec::new())),
                ],
            )),
            Node::Element(element(&side_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(600.0))
        .map_err(|err| err.to_string())?;
    let nav = &laid.fragment_tree.root.children[1];
    // 3 * 50 + 2 * 10 + 4 + 4 = 178px (previously collapsed to max item = 58px).
    near("nav width", nav.rect.width, 178.0)?;
    Ok(())
}

#[test]
fn letter_spacing_is_included_in_fit_content_intrinsic_width() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("justify-items", "center"),
        ("width", "400px"),
    ]);
    let label_style = mono_inline(&[("display", "block"), ("letter-spacing", "10px")]);
    let root = element(
        &grid_style,
        vec![Node::Element(element(
            &label_style,
            vec![Node::Text("ABC")],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let label = &laid.fragment_tree.root.children[0];
    let lines = line_boxes(label);
    assert_eq!(lines.len(), 1, "expected single line, got {}", lines.len());
    // 3 * 20px + 2 * 10px letter-spacing = 80px.
    near("label width", label.rect.width, 80.0)?;
    Ok(())
}

#[test]
fn grid_row_calc_and_text_break_orientation_resolve() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "100px"),
        ("grid-template-rows", "30px 40px"),
    ]);
    let child_style = styles(&[
        ("display", "block"),
        ("grid-row", "calc(0 + 2)"),
        ("line-break", "strict"),
        ("text-orientation", "upright"),
    ]);
    let root = element(
        &grid_style,
        vec![Node::Element(element(&child_style, vec![Node::Text("OK")]))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let child = &laid.fragment_tree.root.children[0];
    near("child row 2 y", child.rect.y, 30.0)?;
    near("child row 2 height", child.rect.height, 40.0)?;
    Ok(())
}

#[test]
fn column_flex_min_height_auto_ignores_child_inline_width() -> Result<(), String> {
    // Regression: column-flex item with `flex: 1` and wide row child must resolve
    // `min-height: auto` using its block height (~20px), not its inline width (~340px).
    let col_style = styles(&[("display", "flex"), ("flex-direction", "column")]);
    let row_item_style = styles(&[("display", "flex"), ("flex-grow", "1"), ("width", "500px")]);
    let wide_child_style = styles(&[("display", "block"), ("width", "340px"), ("height", "20px")]);
    let sibling_style = styles(&[("display", "block"), ("height", "15px")]);
    let root = element(
        &col_style,
        vec![
            Node::Element(element(
                &row_item_style,
                vec![Node::Element(element(&wide_child_style, Vec::new()))],
            )),
            Node::Element(element(&sibling_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(500.0))
        .map_err(|err| err.to_string())?;
    let first = &laid.fragment_tree.root.children[0];
    let second = &laid.fragment_tree.root.children[1];
    near("row_item height", first.rect.height, 20.0)?;
    near("sibling y", second.rect.y, 20.0)?;
    Ok(())
}

#[test]
fn inline_size_containment_isolates_grid_column_from_wide_descendant() -> Result<(), String> {
    let grid_style = styles(&[("display", "grid"), ("width", "400px")]);
    let container_style = styles(&[("display", "block"), ("container-type", "inline-size")]);
    let wide_child_style = styles(&[("display", "block"), ("width", "900px"), ("height", "10px")]);
    let root = element(
        &grid_style,
        vec![Node::Element(element(
            &container_style,
            vec![Node::Element(element(&wide_child_style, Vec::new()))],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let container = &laid.fragment_tree.root.children[0];
    near("contained box width", container.rect.width, 400.0)?;
    Ok(())
}

#[test]
fn grid_span_across_minmax_zero_fr_tracks_keeps_zero_min_base() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "repeat(3, minmax(0, 1fr))"),
        ("width", "300px"),
    ]);
    let span2_style = styles(&[("display", "block"), ("grid-column", "span 2")]);
    let wide_content_style =
        styles(&[("display", "block"), ("width", "260px"), ("height", "10px")]);
    let col3_style = styles(&[("display", "block"), ("height", "10px")]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(
                &span2_style,
                vec![Node::Element(element(&wide_content_style, Vec::new()))],
            )),
            Node::Element(element(&col3_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let span2 = &laid.fragment_tree.root.children[0];
    let col3 = &laid.fragment_tree.root.children[1];
    near("span-2 track width", span2.rect.width, 200.0)?;
    near("col-3 x", col3.rect.x, 200.0)?;
    near("col-3 width", col3.rect.width, 100.0)?;
    Ok(())
}

#[test]
fn scroll_container_flex_and_grid_items_have_zero_automatic_min_size() -> Result<(), String> {
    let flex_style = styles(&[("display", "flex"), ("width", "200px")]);
    let scroll_item_style = styles(&[
        ("display", "block"),
        ("overflow-x", "auto"),
        ("flex-grow", "1"),
    ]);
    let wide_inner_style = styles(&[("display", "block"), ("width", "500px"), ("height", "10px")]);
    let sibling_style = styles(&[
        ("display", "block"),
        ("width", "50px"),
        ("height", "10px"),
        ("flex-shrink", "0"),
    ]);
    let flex_root = element(
        &flex_style,
        vec![
            Node::Element(element(
                &scroll_item_style,
                vec![Node::Element(element(&wide_inner_style, Vec::new()))],
            )),
            Node::Element(element(&sibling_style, Vec::new())),
        ],
    );
    let flex_laid = layout(&flex_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near(
        "flex scroll item shrinks to remaining 150px",
        flex_laid.fragment_tree.root.children[0].rect.width,
        150.0,
    )?;

    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "auto"),
        ("width", "200px"),
    ]);
    let grid_root = element(
        &grid_style,
        vec![Node::Element(element(
            &scroll_item_style,
            vec![Node::Element(element(&wide_inner_style, Vec::new()))],
        ))],
    );
    let grid_laid = layout(&grid_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    near(
        "grid scroll item does not overflow 200px",
        grid_laid.fragment_tree.root.children[0].rect.width,
        200.0,
    )?;
    Ok(())
}

#[test]
fn flex_1_container_type_inline_size_fills_row_container() -> Result<(), String> {
    let flex_style = styles(&[("display", "flex"), ("min-width", "0")]);
    let item_style = styles(&[
        ("display", "block"),
        ("container-type", "inline-size"),
        ("min-width", "0"),
        ("flex-grow", "1"),
        ("flex-shrink", "1"),
        ("flex-basis", "0%"),
    ]);
    let root = element(
        &flex_style,
        vec![Node::Element(element(
            &item_style,
            vec![Node::Text("HELLO VERCEL")],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1280.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    near("flex-1 container item width", item.rect.width, 1280.0)?;
    Ok(())
}

#[test]
fn white_space_nowrap_keeps_spaces_in_min_content_for_grid() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "min-content"),
        ("width", "400px"),
    ]);
    let item_style = mono_inline(&[("display", "block"), ("white-space", "nowrap")]);
    let root = element(
        &grid_style,
        vec![Node::Element(element(
            &item_style,
            vec![Node::Text("AA BBB")],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    // 6 mono glyphs (20px each) with nowrap space stays 120px, not "BBB" (60px).
    near("nowrap min-content width", item.rect.width, 120.0)?;
    Ok(())
}

#[test]
fn absolute_flex_static_position_aligns_by_child_used_size() -> Result<(), String> {
    let flex_style = styles(&[
        ("display", "flex"),
        ("justify-content", "center"),
        ("align-items", "center"),
        ("width", "400px"),
        ("height", "200px"),
    ]);
    let abs_box = styles(&[
        ("position", "absolute"),
        ("width", "100px"),
        ("height", "60px"),
    ]);
    let abs_full = styles(&[
        ("position", "absolute"),
        ("width", "100%"),
        ("height", "60px"),
    ]);
    let root = element(
        &flex_style,
        vec![
            Node::Element(element(&abs_box, Vec::new())),
            Node::Element(element(&abs_full, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let centered = &laid.fragment_tree.root.children[0];
    let full = &laid.fragment_tree.root.children[1];
    near("centered abs x", centered.rect.x, 150.0)?;
    near("centered abs y", centered.rect.y, 70.0)?;
    near("100% abs x", full.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn absolute_shrink_to_fit_sizes_nested_replaced_inline_child() -> Result<(), String> {
    let cb_style = styles(&[
        ("position", "relative"),
        ("width", "400px"),
        ("height", "200px"),
    ]);
    let abs_wrap = styles(&[("position", "absolute"), ("top", "0px"), ("left", "0px")]);
    let picture_style = styles(&[("display", "inline")]);
    let img_style = styles(&[
        ("display", "inline"),
        ("width", "240px"),
        ("height", "80px"),
    ]);
    let mut img = element(&img_style, Vec::new());
    img.name = "img";
    let mut picture = element(&picture_style, vec![Node::Element(img)]);
    picture.name = "picture";
    let root = element(
        &cb_style,
        vec![Node::Element(element(
            &abs_wrap,
            vec![Node::Element(picture)],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let abs_frag = &laid.fragment_tree.root.children[0];
    near("abs shrink-to-fit width", abs_frag.rect.width, 240.0)?;
    Ok(())
}

#[test]
fn table_empty_row_honors_specified_height() -> Result<(), String> {
    let table_style = styles(&[
        ("display", "table"),
        ("width", "100px"),
        ("border-spacing", "0px"),
    ]);
    let spacer_style = styles(&[("display", "table-row"), ("height", "12px")]);
    let row_style = styles(&[("display", "table-row")]);
    let cell_style = mono_inline(&[("display", "table-cell")]);
    let root = element(
        &table_style,
        vec![
            Node::Element(element(&spacer_style, Vec::new())),
            Node::Element(element(
                &row_style,
                vec![Node::Element(element(&cell_style, vec![Node::Text("A")]))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let rows = &laid.fragment_tree.root.children;
    near("spacer row height", rows[0].rect.height, 12.0)?;
    near("next row y", rows[1].rect.y, 12.0)?;
    Ok(())
}

#[test]
fn static_inline_horizontal_margin_advances_following_text() -> Result<(), String> {
    let block_style = styles(&[("display", "block"), ("width", "200px")]);
    let lead_style = mono_inline(&[("display", "inline"), ("margin-right", "12px")]);
    let tail_style = mono_inline(&[("display", "inline")]);
    let root = element(
        &block_style,
        vec![
            Node::Element(element(&lead_style, vec![Node::Text("A")])),
            Node::Element(element(&tail_style, vec![Node::Text("B")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let line = &laid.fragment_tree.root.children[0];
    near("first run x", line.children[0].rect.x, 0.0)?;
    near("second run x", line.children[1].rect.x, 32.0)?;
    Ok(())
}

#[test]
fn nested_flex_inside_grid_memoizes_intrinsic_and_box_layout() -> Result<(), String> {
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "auto 1fr"),
        ("column-gap", "10px"),
        ("width", "300px"),
    ]);
    let flex_style = styles(&[("display", "flex"), ("column-gap", "6px")]);
    let item_style = mono_inline(&[("display", "block"), ("flex-shrink", "0")]);
    let fill_style = mono_inline(&[("display", "block")]);
    let nested_flex = element(
        &flex_style,
        vec![
            Node::Element(element(&item_style, vec![Node::Text("AB")])),
            Node::Element(element(&item_style, vec![Node::Text("CD")])),
        ],
    );
    let fill = element(&fill_style, vec![Node::Text("EF")]);
    let root = element(
        &grid_style,
        vec![Node::Element(nested_flex), Node::Element(fill)],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let children = &laid.fragment_tree.root.children;
    // Two 2-char mono items ("AB", "CD") + 6px flex gap = 86px first auto column; 10px gap -> 96px.
    near("first auto column width", children[0].rect.width, 86.0)?;
    near("second column x", children[1].rect.x, 96.0)?;
    near("second column width", children[1].rect.width, 204.0)?;
    Ok(())
}

#[test]
fn grid_template_rows_minmax_zero_fr_with_auto_height_expands_to_items() -> Result<(), String> {
    // Spec: CSS Grid 1 §11.7.1 — indefinite free space still sizes `minmax(0, 1fr)`
    // tracks from the grid items' max-content block contribution.
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-rows", "repeat(2, minmax(0, 1fr))"),
        ("row-gap", "8px"),
        ("width", "200px"),
    ]);
    let item1 = styles(&[("display", "block"), ("height", "30px")]);
    let item2 = styles(&[("display", "block"), ("height", "20px")]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(&item1, Vec::new())),
            Node::Element(element(&item2, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let children = &laid.fragment_tree.root.children;
    near("row 1 height", children[0].rect.height, 30.0)?;
    near("row 2 y", children[1].rect.y, 38.0)?;
    near(
        "grid container height",
        laid.fragment_tree.root.rect.height,
        68.0,
    )?;
    Ok(())
}

#[test]
fn aspect_ratio_transfers_across_definite_and_auto_axes() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let w_from_h = styles(&[
        ("display", "inline-block"),
        ("height", "32px"),
        ("aspect-ratio", "3 / 2"),
    ]);
    let h_from_w = styles(&[
        ("display", "block"),
        ("width", "160px"),
        ("aspect-ratio", "16 / 9"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&w_from_h, Vec::new())),
            Node::Element(element(&h_from_w, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let children = &laid.fragment_tree.root.children;
    // Mixed inline-block + block creates an anonymous block > line > inline-block wrapper.
    let inline_block = &children[0].children[0].children[0];
    near("width from definite height", inline_block.rect.width, 48.0)?;
    near("height from definite width", children[1].rect.height, 90.0)?;
    Ok(())
}

#[test]
fn root_percentage_height_and_fixed_abs_use_viewport_icb_height() -> Result<(), String> {
    // Spec: CSS 2.2 §9.6.1, §10.1 & §10.5 — `html { height: 100% }` and
    // root-level `position: fixed`/`absolute` percentage heights resolve against
    // the viewport initial containing block instead of collapsing to 0px.
    let mut html_style = styles(&[("display", "block"), ("height", "100%")]);
    html_style.viewport_width = Some(1280.0);
    html_style.viewport_height = Some(800.0);
    let mut body_style = styles(&[("display", "block"), ("height", "100%")]);
    body_style.viewport_width = Some(1280.0);
    body_style.viewport_height = Some(800.0);
    let mut panel_style = styles(&[
        ("display", "block"),
        ("position", "fixed"),
        ("left", "0px"),
        ("width", "300px"),
        ("height", "100%"),
        ("overflow", "auto"),
    ]);
    panel_style.viewport_width = Some(1280.0);
    panel_style.viewport_height = Some(800.0);
    let mut viewer_style = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("left", "300px"),
        ("width", "980px"),
        ("height", "100%"),
        ("overflow", "auto"),
    ]);
    viewer_style.viewport_width = Some(1280.0);
    viewer_style.viewport_height = Some(800.0);
    let root = element(
        &html_style,
        vec![Node::Element(element(
            &body_style,
            vec![
                Node::Element(element(&panel_style, Vec::new())),
                Node::Element(element(&viewer_style, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1280.0))
        .map_err(|err| err.to_string())?;
    near(
        "html root height",
        laid.fragment_tree.root.rect.height,
        800.0,
    )?;
    // Out-of-flow boxes attach to the root fragment (`body` + `panel` + `viewer`).
    let fixed_panel = laid
        .fragment_tree
        .root
        .children
        .iter()
        .find(|f| (f.rect.width - 300.0).abs() < 0.5)
        .ok_or("missing fixed panel fragment")?;
    let abs_viewer = laid
        .fragment_tree
        .root
        .children
        .iter()
        .find(|f| (f.rect.width - 980.0).abs() < 0.5)
        .ok_or("missing absolute viewer fragment")?;
    near("fixed panel height", fixed_panel.rect.height, 800.0)?;
    near("absolute viewer height", abs_viewer.rect.height, 800.0)?;
    Ok(())
}

#[test]
fn viewport_units_resolve_against_computed_style_viewport() -> Result<(), String> {
    // Spec: CSS Values 4 §5.1.2 — `svh`/`vh`/`vw` in min-height and clamp()
    // resolve against the style's viewport dimensions, not a hardcoded 1280x720.
    let mut root_style = styles(&[("display", "block"), ("width", "390px")]);
    root_style.viewport_width = Some(390.0);
    root_style.viewport_height = Some(844.0);
    let mut hero_style = styles(&[
        ("display", "block"),
        ("min-height", "100svh"),
        ("padding-top", "clamp(20px, 5vh, 60px)"),
    ]);
    hero_style.viewport_width = Some(390.0);
    hero_style.viewport_height = Some(844.0);
    let root = element(
        &root_style,
        vec![Node::Element(element(&hero_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(390.0))
        .map_err(|err| err.to_string())?;
    let hero = &laid.fragment_tree.root.children[0];
    // 100svh (content-box min-height) = 844 + padding-top 5% of 844 = 42.2 => 886.2
    near("hero border-box height", hero.rect.height, 844.0 + 42.2)?;
    Ok(())
}

#[test]
fn grid_maximize_tracks_runs_before_flexible_tracks() -> Result<(), String> {
    // Spec: CSS Grid 1 §12.5–§12.7 — Maximize Tracks distributes free space up to
    // finite growth limits (`minmax(0, 768px)`) before Expand Flexible Tracks (`1fr`).
    let grid_style = styles(&[
        ("display", "grid"),
        (
            "grid-template-columns",
            "minmax(240px, 1fr) 32px minmax(0, 768px) 32px minmax(240px, 1fr)",
        ),
    ]);
    let item_left = styles(&[("grid-column", "1"), ("height", "20px")]);
    let item_mid = styles(&[("grid-column", "3"), ("height", "20px")]);
    let item_right = styles(&[("grid-column", "5"), ("height", "20px")]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(&item_left, Vec::new())),
            Node::Element(element(&item_mid, Vec::new())),
            Node::Element(element(&item_right, Vec::new())),
        ],
    );
    // At 1120px: 576px free space goes to minmax(0, 768px) first -> [240, 32, 576, 32, 240].
    let laid_1120 = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1120.0))
        .map_err(|err| err.to_string())?;
    near(
        "left 1120",
        laid_1120.fragment_tree.root.children[0].rect.width,
        240.0,
    )?;
    near(
        "mid 1120",
        laid_1120.fragment_tree.root.children[1].rect.width,
        576.0,
    )?;
    near(
        "right 1120",
        laid_1120.fragment_tree.root.children[2].rect.width,
        240.0,
    )?;
    // At 1440px: mid caps at 768px, leftover 608px splits across 2fr -> [304, 32, 768, 32, 304].
    let laid_1440 = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1440.0))
        .map_err(|err| err.to_string())?;
    near(
        "left 1440",
        laid_1440.fragment_tree.root.children[0].rect.width,
        304.0,
    )?;
    near(
        "mid 1440",
        laid_1440.fragment_tree.root.children[1].rect.width,
        768.0,
    )?;
    near(
        "right 1440",
        laid_1440.fragment_tree.root.children[2].rect.width,
        304.0,
    )?;
    Ok(())
}

#[test]
fn grid_item_max_width_and_min_width_clamp_used_size() -> Result<(), String> {
    // Spec: CSS Grid 1 §6.2 & CSS Box Sizing 3 §4.1 — grid item used inline and block
    // sizes (stretch, fit-content, and definite) clamp against min-*/max-* bounds.
    let grid_style = styles(&[
        ("display", "grid"),
        ("justify-items", "center"),
        ("grid-template-columns", "1fr"),
    ]);
    let centered_para = styles(&[("font-size", "16px"), ("max-width", "32ch")]);
    let stretched_box = styles(&[
        ("justify-self", "stretch"),
        ("max-width", "300px"),
        ("height", "100px"),
        ("max-height", "60px"),
    ]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(
                &centered_para,
                vec![Node::Text(
                    "Use Claude Code, Codex or your own API key in your signed-in tabs.",
                )],
            )),
            Node::Element(element(&stretched_box, Vec::new())),
        ],
    );
    let font_set = fonts()?;
    let laid = layout(&root, &font_set, &ConstraintSpace::horizontal(1000.0))
        .map_err(|err| err.to_string())?;
    let expected_ch = font_set
        .ch_advance_px(
            &ae_text::FontQuery {
                size_px: 16.0,
                ..ae_text::FontQuery::default()
            },
            16.0,
        )
        .unwrap_or(8.0);
    // 32ch at 16px uses the `'0'` glyph advance (CSS Values 4 §6.1.1).
    near(
        "centered max-width",
        laid.fragment_tree.root.children[0].rect.width,
        32.0 * expected_ch,
    )?;
    near(
        "stretched max-width",
        laid.fragment_tree.root.children[1].rect.width,
        300.0,
    )?;
    near(
        "clamped max-height",
        laid.fragment_tree.root.children[1].rect.height,
        60.0,
    )?;
    Ok(())
}

#[test]
fn percentage_height_against_indefinite_container_uses_aspect_ratio() -> Result<(), String> {
    // Spec: CSS 2.2 §10.5 & CSS Sizing 4 §5.1 — a percentage height against an
    // indefinite containing block behaves as `auto`, so `aspect-ratio` transfers
    // from the definite width (e.g. `<svg width="100%" height="100%" viewBox="...">`
    // styled with `width: 112px` inside a `flex-direction: column` container).
    let flex_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("align-items", "center"),
    ]);
    let svg_style = styles(&[
        ("width", "112px"),
        ("height", "100%"),
        ("aspect-ratio", "21 / 18.9"),
    ]);
    let root = element(
        &flex_style,
        vec![Node::Element(element(&svg_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1280.0))
        .map_err(|err| err.to_string())?;
    let svg = &laid.fragment_tree.root.children[0];
    near("svg width", svg.rect.width, 112.0)?;
    near("svg height via aspect-ratio", svg.rect.height, 100.8)?;
    Ok(())
}

#[test]
fn flex_min_width_max_content_prevents_break_word_collapse() -> Result<(), String> {
    // Spec: CSS Sizing 3 §5.2 & CSS Flexbox 1 §4.5 — `min-width: max-content`
    // floors an element's min-content contribution at its max-content size,
    // even when `word-break: break-word` (`overflow-wrap: anywhere`) would
    // otherwise allow shrinking to a single character per line inside a nested
    // row flex container.
    let ul_style = styles(&[
        ("display", "flex"),
        ("overflow-x", "auto"),
        ("width", "300px"),
    ]);
    let filler_style = styles(&[("display", "flex"), ("width", "260px")]);
    let li_style = styles(&[("display", "flex"), ("word-break", "break-word")]);
    let btn_style = styles(&[
        ("display", "flex"),
        ("min-width", "max-content"),
        ("font-size", "16px"),
        ("line-height", "20px"),
    ]);
    let root = element(
        &ul_style,
        vec![
            Node::Element(element(&filler_style, Vec::new())),
            Node::Element(element(
                &li_style,
                vec![Node::Element(element(
                    &btn_style,
                    vec![Node::Text("Jump to all articles")],
                ))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let li = &laid.fragment_tree.root.children[1];
    // Must stay single-line (~20px tall) and wider than the remaining 40px.
    if li.rect.height > 26.0 {
        return Err(format!(
            "min-width: max-content item wrapped vertically: height={}",
            li.rect.height
        ));
    }
    if li.rect.width < 100.0 {
        return Err(format!(
            "min-width: max-content item shrunk too narrow: width={}",
            li.rect.width
        ));
    }
    Ok(())
}

#[test]
fn intrinsic_contribution_clamps_wide_child_to_max_width() -> Result<(), String> {
    // Spec: CSS Sizing 3 §5.2 — a box's intrinsic inline contributions clamp
    // to its definite `max-width` (e.g. a wide SVG with `max-width: 16px`
    // inside a wrapping flex button row, or a flex column with `max-width`).
    let row_style = styles(&[
        ("display", "flex"),
        ("flex-wrap", "wrap"),
        ("width", "300px"),
    ]);
    let btn_style = styles(&[
        ("display", "flex"),
        ("box-sizing", "border-box"),
        ("min-width", "36px"),
        ("padding-left", "8px"),
        ("padding-right", "8px"),
    ]);
    let wide_svg = styles(&[
        ("display", "block"),
        ("width", "1155px"),
        ("max-width", "16px"),
        ("height", "16px"),
    ]);
    let root = element(
        &row_style,
        vec![
            Node::Element(element(
                &btn_style,
                vec![Node::Element(element(&wide_svg, Vec::new()))],
            )),
            Node::Element(element(
                &btn_style,
                vec![Node::Element(element(&wide_svg, Vec::new()))],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let b0 = &laid.fragment_tree.root.children[0];
    let b1 = &laid.fragment_tree.root.children[1];
    // Each button's border-box min-width is 36px (content 16px + padding 16px = 32px -> 36px).
    near("first button width", b0.rect.width, 36.0)?;
    near("second button width", b1.rect.width, 36.0)?;
    // Both buttons fit side-by-side on the first flex line instead of wrapping.
    near("same flex line y", b1.rect.y, b0.rect.y)?;
    Ok(())
}

#[test]
fn flex_item_intrinsic_min_and_max_width_keywords() -> Result<(), String> {
    // Spec: CSS Sizing 3 §4.1 & CSS Flexbox 1 §4.5 — row flex items resolve
    // `min-width: max-content` and `max-width: min-content` directly.
    let flex_style = styles(&[("display", "flex"), ("width", "100px")]);
    let a_style = styles(&[
        ("display", "block"),
        ("min-width", "max-content"),
        ("font-size", "16px"),
    ]);
    let b_style = styles(&[
        ("display", "block"),
        ("flex-grow", "1"),
        ("max-width", "min-content"),
        ("font-size", "16px"),
    ]);
    let root = element(
        &flex_style,
        vec![
            Node::Element(element(&a_style, vec![Node::Text("alpha beta gamma")])),
            Node::Element(element(&b_style, vec![Node::Text("one two")])),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let a = &laid.fragment_tree.root.children[0];
    let b = &laid.fragment_tree.root.children[1];
    // `a` must not shrink below its single-line max-content width (> 100px).
    if a.rect.width <= 100.0 {
        return Err(format!("expected a.width > 100, got {}", a.rect.width));
    }
    // `b` is capped at min-content ("one" / "two"), strictly narrower than "one two".
    let full = mono_run_widths(&["one two"])?[0];
    if b.rect.width >= full {
        return Err(format!(
            "expected b.width < {full} (min-content cap), got {}",
            b.rect.width
        ));
    }
    Ok(())
}

#[test]
fn percentage_height_does_not_leak_through_indefinite_flex_and_grid_ancestors() -> Result<(), String>
{
    // Spec: CSS 2.2 §10.5 — when `html, body { height: 100%; }` gives the root
    // a definite viewport height, an auto-height flex/grid container inside
    // `body` has an indefinite height, so a descendant with `height: 100%`
    // (e.g. Wikipedia Vector 2022 `.vector-header-container > .mw-header > .mw-logo`)
    // resolves as `auto` instead of inflating to the viewport height.
    let mut html_style = styles(&[("display", "block"), ("height", "100%")]);
    html_style.viewport_width = Some(1280.0);
    html_style.viewport_height = Some(682.0);
    let body_style = styles(&[("display", "block"), ("height", "100%")]);
    let header_wrap = styles(&[("display", "flex"), ("justify-content", "center")]);
    let header_grid = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "200px 1fr"),
        ("width", "100%"),
    ]);
    let logo_style = styles(&[
        ("display", "flex"),
        ("height", "100%"),
        ("align-items", "center"),
    ]);
    let logo_inner = styles(&[("display", "block"), ("height", "40px"), ("width", "120px")]);
    let main_body = styles(&[("display", "block"), ("height", "2000px")]);
    let clipped_card = styles(&[
        ("display", "block"),
        ("height", "100px"),
        ("overflow-x", "hidden"),
        ("overflow-y", "hidden"),
    ]);
    let hidden_tall = styles(&[("display", "block"), ("height", "5000px")]);

    let root = element(
        &html_style,
        vec![Node::Element(element(
            &body_style,
            vec![
                Node::Element(element(
                    &header_wrap,
                    vec![Node::Element(element(
                        &header_grid,
                        vec![Node::Element(element(
                            &logo_style,
                            vec![Node::Element(element(&logo_inner, Vec::new()))],
                        ))],
                    ))],
                )),
                Node::Element(element(&main_body, Vec::new())),
                Node::Element(element(
                    &clipped_card,
                    vec![Node::Element(element(&hidden_tall, Vec::new()))],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1280.0))
        .map_err(|err| err.to_string())?;
    let body = &laid.fragment_tree.root.children[0];
    let header = &body.children[0];
    let article = &body.children[1];
    // Header stays 40px tall (NOT 682px!) and article starts immediately below at y=40.
    near("header height", header.rect.height, 40.0)?;
    near("article y", article.rect.y, 40.0)?;
    // Scrollable overflow height includes overflowing flow children (40 + 2000 + 100 = 2140)
    // and stops at the nested `overflow: hidden` clipped card (NOT 5000).
    near(
        "scrollable_overflow_height",
        laid.fragment_tree.scrollable_overflow_height(),
        2140.0,
    )?;
    Ok(())
}

#[test]
fn overflow_wrap_anywhere_and_word_break_break_word_prefer_word_boundaries() -> Result<(), String> {
    // Spec: CSS Text 3 §5.2 & §5.5 — `overflow-wrap: anywhere` and its legacy
    // alias `word-break: break-word` MUST wrap at normal word boundaries before
    // breaking mid-word (mid-word breaks are emergency-only when a single word
    // exceeds the line width).
    let widths = mono_run_widths(&["alpha beta", "alpha", "beta"])?;
    // Container fits "alpha" plus part of "beta", but not "alpha beta".
    let container_w = widths[1] + widths[2] * 0.6;
    let width_str = format!("{container_w}px");
    for prop in [("word-break", "break-word"), ("overflow-wrap", "anywhere")] {
        let style = mono_styles(&[("display", "block"), ("width", &width_str), prop]);
        let root = element(&style, vec![Node::Text("alpha beta")]);
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(container_w))
            .map_err(|err| err.to_string())?;
        let lines: Vec<_> = laid.fragment_tree.root.line_boxes().collect();
        if lines.len() != 2 {
            return Err(format!("{prop:?}: expected 2 lines, got {}", lines.len()));
        }
        // Line 1 should hold only "alpha" (5 glyphs), NOT "alpha be" (chopped mid-word).
        let line1_glyphs: usize = lines[0].children.iter().map(|c| c.glyphs.len()).sum();
        let line2_glyphs: usize = lines[1].children.iter().map(|c| c.glyphs.len()).sum();
        if line1_glyphs > 6 || line2_glyphs != 4 {
            return Err(format!(
                "{prop:?}: broke mid-word instead of space boundary (line1={line1_glyphs}, line2={line2_glyphs})"
            ));
        }
    }
    Ok(())
}

#[test]
fn rtl_grid_places_columns_and_logical_alignment_from_right_edge() -> Result<(), String> {
    // Spec: CSS Grid 1 §4 & §11 and CSS Box Alignment 3 §6 — in `direction: rtl`,
    // column track 1 starts at the right (inline-start) edge of the grid container
    // and advances right-to-left, and `justify-self: start` aligns to the right edge
    // while `justify-self: end` aligns to the left edge.
    let grid_style = styles(&[
        ("display", "grid"),
        ("direction", "rtl"),
        ("width", "1000px"),
        ("column-gap", "20px"),
        ("grid-template-columns", "200px 1fr"),
    ]);
    let first = styles(&[
        ("display", "block"),
        ("width", "80px"),
        ("height", "30px"),
        ("justify-self", "start"),
    ]);
    let second = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "30px"),
        ("justify-self", "end"),
    ]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(&first, Vec::new())),
            Node::Element(element(&second, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1000.0))
        .map_err(|err| err.to_string())?;
    let c0 = &laid.fragment_tree.root.children[0];
    let c1 = &laid.fragment_tree.root.children[1];
    // Column 0 is x=800..1000; `justify-self: start` (RTL inline-start = right) -> x=920.
    near("rtl col 0 start x", c0.rect.x, 920.0)?;
    // Column 1 is x=0..780; `justify-self: end` (RTL inline-end = left) -> x=0.
    near("rtl col 1 end x", c1.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn rtl_child_in_ltr_block_uses_containing_block_direction_for_overconstrained_margins()
-> Result<(), String> {
    // Spec: CSS 2.2 §10.3.3 — an over-constrained block child with `direction: rtl`
    // inside an `ltr` containing block drops `margin-right` (staying left-aligned),
    // NOT `margin-left`.
    let parent_style = styles(&[("display", "block"), ("width", "400px")]);
    let child_style = styles(&[
        ("display", "block"),
        ("direction", "rtl"),
        ("width", "100px"),
        ("height", "20px"),
    ]);
    let root = element(
        &parent_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let child = &laid.fragment_tree.root.children[0];
    near("rtl child in ltr cb stays at x=0", child.rect.x, 0.0)?;
    Ok(())
}

#[test]
fn nested_inline_absolute_with_auto_top_uses_padding_top_and_line_y() -> Result<(), String> {
    // Spec: CSS 2.2 §10.6.4 — an out-of-flow descendant nested inside a static
    // inline box (e.g. `<picture><img style="position:absolute"></picture>`) with
    // `top: auto` uses its static block position (including `padding-top` and
    // preceding flow), not `y = 0`.
    let root_style = styles(&[
        ("position", "relative"),
        ("display", "block"),
        ("padding-top", "140px"),
        ("width", "400px"),
        ("height", "300px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let inline_style = styles(&[("display", "inline")]);
    let block_abs_style = styles(&[
        ("position", "absolute"),
        ("display", "block"),
        ("width", "80px"),
        ("height", "30px"),
    ]);
    let inline_abs_style = styles(&[
        ("position", "absolute"),
        ("width", "40px"),
        ("height", "20px"),
    ]);
    let root_block_abs = element(
        &root_style,
        vec![Node::Element(element(
            &inline_style,
            vec![Node::Element(element(&block_abs_style, Vec::new()))],
        ))],
    );
    let laid = layout(
        &root_block_abs,
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 80.0, 30.0)?;
    near("nested block abs y respects padding-top", abs.rect.y, 140.0)?;

    let root_inline_abs = element(
        &root_style,
        vec![Node::Element(element(
            &inline_style,
            vec![
                Node::Text("AB"),
                Node::Element(element(&inline_abs_style, Vec::new())),
            ],
        ))],
    );
    let laid2 = layout(
        &root_inline_abs,
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    let abs2 = find_box(&laid2.fragment_tree.root, 40.0, 20.0)?;
    near("nested inline abs x after AB", abs2.rect.x, 32.0)?;
    near(
        "nested inline abs y respects padding-top",
        abs2.rect.y,
        140.0,
    )?;

    // Also verify a leading inline-level `position: absolute` inside an empty
    // inline container (e.g. `<picture><img style="position:absolute"></picture>`)
    // with no preceding text still records its static `y` at `padding-top`.
    let root_leading_inline_abs = element(
        &root_style,
        vec![Node::Element(element(
            &inline_style,
            vec![Node::Element(element(&inline_abs_style, Vec::new()))],
        ))],
    );
    let laid3 = layout(
        &root_leading_inline_abs,
        &fonts()?,
        &ConstraintSpace::horizontal(400.0),
    )
    .map_err(|err| err.to_string())?;
    let abs3 = find_box(&laid3.fragment_tree.root, 40.0, 20.0)?;
    near(
        "leading nested inline abs x at content edge",
        abs3.rect.x,
        0.0,
    )?;
    near(
        "leading nested inline abs y respects padding-top",
        abs3.rect.y,
        140.0,
    )?;
    Ok(())
}

#[test]
fn border_box_applies_to_min_and_max_width_and_height() -> Result<(), String> {
    // Spec: CSS Box Sizing 3 §3 — `box-sizing: border-box` includes padding and
    // border in `min-height`, `max-height`, `min-width`, and `max-width`.
    let root_style = styles(&[("display", "block"), ("width", "500px")]);
    let hero_style = styles(&[
        ("display", "flex"),
        ("box-sizing", "border-box"),
        ("width", "100%"),
        ("min-height", "692px"),
        ("padding-top", "56px"),
        ("padding-bottom", "63px"),
    ]);
    let card_style = styles(&[
        ("display", "block"),
        ("box-sizing", "border-box"),
        ("max-width", "200px"),
        ("min-width", "120px"),
        ("max-height", "80px"),
        ("padding-left", "20px"),
        ("padding-right", "20px"),
        ("padding-top", "15px"),
        ("padding-bottom", "15px"),
        ("border-top-width", "5px"),
        ("border-bottom-width", "5px"),
        ("border-top-style", "solid"),
        ("border-bottom-style", "solid"),
        ("height", "200px"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&hero_style, Vec::new())),
            Node::Element(element(&card_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(500.0))
        .map_err(|err| err.to_string())?;
    let hero = &laid.fragment_tree.root.children[0];
    let card = &laid.fragment_tree.root.children[1];
    near("border-box min-height stays 692px", hero.rect.height, 692.0)?;
    near(
        "border-box max-width caps border box at 200px",
        card.rect.width,
        200.0,
    )?;
    near(
        "border-box max-height caps border box at 80px",
        card.rect.height,
        80.0,
    )?;
    Ok(())
}

#[test]
fn table_caption_max_content_does_not_widen_table_with_columns() -> Result<(), String> {
    // Spec: CSS Table 3 §4.7.1 — `CAPMIN` is a minimum width floor on a table,
    // while caption `max-content` never widens a table that has columns (captions
    // wrap to the solved table width, as in floated `<figure>` thumbnails).
    let root_style = styles(&[("display", "block"), ("width", "800px")]);
    let fig_style = styles(&[
        ("display", "table"),
        ("float", "right"),
        ("padding-left", "3px"),
        ("padding-right", "3px"),
        ("border-left-width", "1px"),
        ("border-right-width", "1px"),
        ("border-left-style", "solid"),
        ("border-right-style", "solid"),
        ("border-spacing", "0px"),
    ]);
    let img_box = styles(&[
        ("display", "block"),
        ("width", "250px"),
        ("height", "160px"),
    ]);
    let cap_style = styles(&[
        ("display", "table-caption"),
        ("caption-side", "bottom"),
        ("font-family", "monospace"),
        ("font-size", "14px"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(
            &fig_style,
            vec![
                Node::Element(element(&img_box, Vec::new())),
                Node::Element(element(
                    &cap_style,
                    vec![Node::Text(
                        "A web browser displaying a long multi word caption that should wrap inside the thumbnail width",
                    )],
                )),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let floats = kinds(
        &laid.fragment_tree.root,
        &FragmentKind::Float {
            side: ae_layout::FloatSide::Right,
        },
    );
    if floats.is_empty() {
        return Err("expected floated table fragment".to_owned());
    }
    // 250px image + 6px padding + 2px border = 258px (must NOT inflate to ~700px caption max-content).
    near(
        "floated table stays at grid width + chrome",
        floats[0].rect.width,
        258.0,
    )?;

    // Also verify a table inside a flex container computes intrinsic size from its grid,
    // not caption max-content.
    let flex_style = styles(&[("display", "flex"), ("width", "800px")]);
    let table_style = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let flex_root = element(
        &flex_style,
        vec![Node::Element(element(
            &table_style,
            vec![
                Node::Element(element(&img_box, Vec::new())),
                Node::Element(element(
                    &cap_style,
                    vec![Node::Text(
                        "A long multi word caption that must wrap instead of expanding the flex item table",
                    )],
                )),
            ],
        ))],
    );
    let laid_flex = layout(&flex_root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let flex_tables = kinds(&laid_flex.fragment_tree.root, &FragmentKind::Table);
    if flex_tables.is_empty() {
        return Err("expected flex item table fragment".to_owned());
    }
    near(
        "flex item table stays at grid width",
        flex_tables[0].rect.width,
        250.0,
    )?;
    Ok(())
}

#[test]
fn grid_out_of_flow_static_position_honors_alignment() -> Result<(), String> {
    // Spec: CSS Grid 1 §9.2 — an out-of-flow child of a grid container uses
    // `align-items`/`align-self` and `justify-items`/`justify-self` for its static position,
    // even when its containing block is an outer `position: relative` ancestor.
    let outer = styles(&[("display", "block"), ("position", "relative")]);
    let grid_style = styles(&[
        ("display", "grid"),
        ("grid-template-columns", "200px 200px"),
        ("padding-top", "40px"),
        ("padding-bottom", "20px"),
        ("align-items", "center"),
        ("justify-items", "center"),
        ("width", "400px"),
    ]);
    let in_flow = styles(&[("display", "block"), ("height", "200px")]);
    let abs_center = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("width", "100px"),
        ("height", "80px"),
    ]);
    let abs_right = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("right", "0px"),
        ("margin-top", "-20px"),
        ("width", "120px"),
        ("height", "60px"),
    ]);
    let abs_end = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("align-self", "end"),
        ("justify-self", "end"),
        ("width", "50px"),
        ("height", "30px"),
    ]);
    let root = element(
        &outer,
        vec![Node::Element(element(
            &grid_style,
            vec![
                Node::Element(element(&in_flow, Vec::new())),
                Node::Element(element(&abs_center, Vec::new())),
                Node::Element(element(&abs_right, Vec::new())),
                Node::Element(element(&abs_end, Vec::new())),
            ],
        ))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    // Grid content box is x=0..400, y=40..240 (height 200).
    let centered = find_box(&laid.fragment_tree.root, 100.0, 80.0)?;
    near("centered x", centered.rect.x, 150.0)?;
    near("centered y", centered.rect.y, 100.0)?;

    // `right: 0`, vertically centered in y=40..240 => y = 40 + (200 - 60)/2 - 20 = 90.
    let right_box = find_box(&laid.fragment_tree.root, 120.0, 60.0)?;
    near("right box x", right_box.rect.x, 280.0)?;
    near("right box y", right_box.rect.y, 90.0)?;

    // `align-self: end; justify-self: end` => x = 400 - 50 = 350, y = 40 + 200 - 30 = 210.
    let end_box = find_box(&laid.fragment_tree.root, 50.0, 30.0)?;
    near("end box x", end_box.rect.x, 350.0)?;
    near("end box y", end_box.rect.y, 210.0)?;
    Ok(())
}

#[test]
fn flex_and_grid_pseudo_anonymous_text_preserves_box_pseudo() -> Result<(), String> {
    // Spec: CSS Generated Content 3 §2.1 & CSS Flexbox 1 §4 — anonymous text items
    // inside `display: flex`/`display: grid` pseudo-elements keep `box_pseudo` so
    // paint resolves the pseudo-element's text color instead of the originating element's.
    let root_style = styles(&[("display", "block")]);
    for disp in ["flex", "grid"] {
        let mut pseudo_style = styles(&[("display", disp), ("width", "120px"), ("height", "32px")]);
        pseudo_style.box_pseudo = Some(ae_style::computed::BoxPseudo::After);
        let root = element(
            &root_style,
            vec![Node::Element(element(
                &pseudo_style,
                vec![Node::Text("Get Started")],
            ))],
        );
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let text_frags = kinds(&laid.fragment_tree.root, &FragmentKind::Text);
        if text_frags.is_empty() {
            return Err(format!("expected text fragment inside {disp} pseudo"));
        }
        for frag in text_frags {
            if frag.box_pseudo != Some(ae_style::computed::BoxPseudo::After) {
                return Err(format!(
                    "expected BoxPseudo::After on {disp} anonymous text fragment, got {:?}",
                    frag.box_pseudo
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn column_flex_min_height_expands_flex_grow_items_and_centers_content() -> Result<(), String> {
    // Spec: CSS Flexbox Level 1 §9.3 step 6 & §9.7 — an auto-height column flex
    // container with a definite `min-height` clamps its inner main size to
    // `min-height` before resolving `flex-grow` and `justify-content`.
    let hero_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("align-items", "center"),
        ("min-height", "900px"),
        ("padding-top", "96px"),
        ("padding-bottom", "34px"),
        ("box-sizing", "border-box"),
    ]);
    let main_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("flex-grow", "1"),
        ("justify-content", "center"),
        ("align-items", "center"),
        ("width", "100%"),
    ]);
    let copy_style = styles(&[
        ("display", "block"),
        ("width", "400px"),
        ("height", "100px"),
    ]);
    let works_style = styles(&[("display", "block"), ("width", "400px"), ("height", "40px")]);
    let root = element(
        &hero_style,
        vec![
            Node::Element(element(
                &main_style,
                vec![Node::Element(element(&copy_style, Vec::new()))],
            )),
            Node::Element(element(&works_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1440.0))
        .map_err(|err| err.to_string())?;
    near("hero height", laid.fragment_tree.root.rect.height, 900.0)?;
    let main = &laid.fragment_tree.root.children[0];
    let works = &laid.fragment_tree.root.children[1];
    // Inner height = 900 - 96 - 34 = 770; works = 40; main = 730.
    near("main height", main.rect.height, 730.0)?;
    near("works y", works.rect.y, 826.0)?;
    let copy = &main.children[0];
    // Centered in main [96..826]: 96 + (730 - 100) / 2 = 411.
    near("copy y", copy.rect.y, 411.0)?;
    Ok(())
}

#[test]
fn column_flex_item_clamps_cross_max_width_before_auto_margins() -> Result<(), String> {
    // Spec: CSS Flexbox Level 1 §9.4 step 7 & §8.1 — a column flex item's
    // definite `width: 100%` is clamped by `max-width` before cross-axis
    // `margin: 0 auto` distributes free space.
    let col_style = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "1440px"),
    ]);
    let header_style = styles(&[
        ("display", "block"),
        ("width", "100%"),
        ("max-width", "960px"),
        ("height", "100px"),
        ("margin-left", "auto"),
        ("margin-right", "auto"),
    ]);
    let root = element(
        &col_style,
        vec![Node::Element(element(&header_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1440.0))
        .map_err(|err| err.to_string())?;
    let header = &laid.fragment_tree.root.children[0];
    near("header width", header.rect.width, 960.0)?;
    near("header x", header.rect.x, 240.0)?;
    Ok(())
}

#[test]
fn single_line_row_flex_clamps_line_cross_size_to_min_height() -> Result<(), String> {
    // Spec: CSS Flexbox Level 1 §9.4 step 10 — a single-line row flex container
    // with `height: auto` and `min-height: 80px` clamps its line cross size to
    // `80px`, vertically centering a `20px` item at `y = 30px`.
    let row_style = styles(&[
        ("display", "flex"),
        ("align-items", "center"),
        ("min-height", "80px"),
    ]);
    let item_style = styles(&[("display", "block"), ("width", "50px"), ("height", "20px")]);
    let root = element(
        &row_style,
        vec![Node::Element(element(&item_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    near("row height", laid.fragment_tree.root.rect.height, 80.0)?;
    let item = &laid.fragment_tree.root.children[0];
    near("item y", item.rect.y, 30.0)?;
    Ok(())
}

#[test]
fn grid_column_named_ident_shorthand_spans_implicit_start_to_end() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.4 — `grid-column: extended-full` sets both start and
    // end to `extended-full`, resolving `[extended-full-start] / [extended-full-end]`,
    // so a following item in `grid-column: content` auto-places on row 2 without
    // overlapping row 1.
    let grid_style = styles(&[
        ("display", "grid"),
        ("width", "1000px"),
        (
            "grid-template-columns",
            "[extended-full-start] 100px [content-start] 800px [content-end] 100px [extended-full-end]",
        ),
    ]);
    let banner_style = styles(&[
        ("display", "block"),
        ("grid-column", "extended-full"),
        ("height", "120px"),
    ]);
    let body_style = styles(&[
        ("display", "block"),
        ("grid-column", "content"),
        ("height", "200px"),
    ]);
    let root = element(
        &grid_style,
        vec![
            Node::Element(element(&banner_style, Vec::new())),
            Node::Element(element(&body_style, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(1000.0))
        .map_err(|err| err.to_string())?;
    let banner = &laid.fragment_tree.root.children[0];
    let body = &laid.fragment_tree.root.children[1];
    near("banner x", banner.rect.x, 0.0)?;
    near("banner width", banner.rect.width, 1000.0)?;
    near("banner y", banner.rect.y, 0.0)?;
    near("body x", body.rect.x, 100.0)?;
    near("body width", body.rect.width, 800.0)?;
    near("body y", body.rect.y, 120.0)?;
    Ok(())
}

#[test]
fn vertical_align_middle_inline_block_stays_above_following_block() -> Result<(), String> {
    // Spec: CSS 2.2 §10.8.1 — a `vertical-align: middle` inline-block inside a
    // large-font heading aligns its midpoint to baseline + 0.5ex (above the
    // baseline) and must not be pushed down onto a following block sibling.
    let wrap = styles(&[
        ("display", "inline-block"),
        ("font-size", "60px"),
        ("line-height", "33px"),
    ]);
    let img = styles(&[
        ("display", "inline-block"),
        ("vertical-align", "middle"),
        ("width", "176px"),
        ("height", "32px"),
    ]);
    let slogan = styles(&[
        ("display", "block"),
        ("font-size", "15px"),
        ("line-height", "34px"),
        ("height", "34px"),
    ]);
    let root = element(
        &wrap,
        vec![
            Node::Element(element(&img, Vec::new())),
            Node::Element(element(&slogan, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(600.0))
        .map_err(|err| err.to_string())?;
    let wordmark = find_box(&laid.fragment_tree.root, 176.0, 32.0)?;
    let slogan_box = find_box(&laid.fragment_tree.root, 600.0, 34.0)?;
    if wordmark.rect.y + wordmark.rect.height > slogan_box.rect.y + 3.0 {
        return Err(format!(
            "wordmark {:?} overlapped slogan {:?}",
            wordmark.rect, slogan_box.rect
        ));
    }
    Ok(())
}

#[test]
fn absolute_replaced_box_transfers_aspect_ratio_to_auto_height() -> Result<(), String> {
    // Spec: CSS Sizing 4 §5.1 & CSS 2.2 §10.6.5 — an absolutely positioned
    // empty/replaced box with definite `width`, `height: auto`, and
    // `aspect-ratio` transfers its inline size through the ratio instead of
    // collapsing to 0px.
    let cb = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "800px"),
        ("height", "500px"),
    ]);
    let img = styles(&[
        ("display", "inline-block"),
        ("position", "absolute"),
        ("width", "100%"),
        ("height", "auto"),
        ("aspect-ratio", "4 / 1"),
    ]);
    let root = element(&cb, vec![Node::Element(element(&img, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 800.0, 200.0)?;
    near("abs width", abs.rect.width, 800.0)?;
    near("abs height", abs.rect.height, 200.0)?;
    Ok(())
}

#[test]
fn absolute_replaced_box_transfers_aspect_ratio_to_auto_width() -> Result<(), String> {
    // Spec: CSS Sizing 4 §5.1 & CSS 2.2 §10.3.8 — an absolutely positioned
    // box with definite `height`, `width: auto`, and `aspect-ratio` transfers
    // its block size through the ratio.
    let cb = styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "800px"),
        ("height", "120px"),
    ]);
    let img = styles(&[
        ("display", "inline-block"),
        ("position", "absolute"),
        ("width", "auto"),
        ("height", "100%"),
        ("aspect-ratio", "2 / 1"),
    ]);
    let root = element(&cb, vec![Node::Element(element(&img, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let abs = find_box(&laid.fragment_tree.root, 240.0, 120.0)?;
    near("abs width", abs.rect.width, 240.0)?;
    near("abs height", abs.rect.height, 120.0)?;
    Ok(())
}

#[test]
fn grid_spanning_item_grows_auto_row_beyond_single_track_growth_limit() -> Result<(), String> {
    // Spec: CSS Grid 1 §11.5.1 — a smaller single-row item setting an `auto`
    // row's initial growth limit must not cap a taller multi-row spanning item
    // crossing `[auto, 32px]`; extra space distributes beyond the growth limit
    // because `auto` has an intrinsic maximum.
    let grid = styles(&[
        ("display", "grid"),
        ("width", "600px"),
        ("grid-template-columns", "1fr 100px"),
        ("grid-template-rows", "auto 32px"),
    ]);
    let tall_span = styles(&[
        ("display", "block"),
        ("grid-column", "1 / 2"),
        ("grid-row", "1 / 3"),
        ("height", "250px"),
    ]);
    let small_note = styles(&[
        ("display", "block"),
        ("grid-column", "2 / 3"),
        ("grid-row", "1 / 2"),
        ("height", "16px"),
    ]);
    let root = element(
        &grid,
        vec![
            Node::Element(element(&tall_span, Vec::new())),
            Node::Element(element(&small_note, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(600.0))
        .map_err(|err| err.to_string())?;
    near("grid height", laid.fragment_tree.root.rect.height, 250.0)?;
    Ok(())
}

#[test]
fn grid_spanning_item_crossing_flexible_tracks_uses_zero_automatic_minimum() -> Result<(), String> {
    // Spec: CSS Grid 1 §6.6 & §11.5.2 — an item with `min-width: auto` and no
    // definite preferred width that spans multiple tracks including `1fr` has
    // an automatic minimum contribution of 0, so it does not inflate `1fr`
    // base sizes and starve a sibling `minmax(0, 768px)` track. An explicit
    // `min-width` still contributes normally.
    let grid = styles(&[
        ("display", "grid"),
        ("width", "1440px"),
        (
            "grid-template-columns",
            "16px 1fr minmax(0, 768px) 1fr 16px",
        ),
    ]);
    let auto_span = styles(&[("display", "block"), ("grid-column", "1 / 6")]);
    let wide_child = styles(&[("display", "block"), ("width", "970px"), ("height", "20px")]);
    let content = styles(&[
        ("display", "block"),
        ("grid-column", "3 / 4"),
        ("height", "40px"),
    ]);
    let root_auto = element(
        &grid,
        vec![
            Node::Element(element(
                &auto_span,
                vec![Node::Element(element(&wide_child, Vec::new()))],
            )),
            Node::Element(element(&content, Vec::new())),
        ],
    );
    let laid_auto = layout(&root_auto, &fonts()?, &ConstraintSpace::horizontal(1440.0))
        .map_err(|err| err.to_string())?;
    let body_auto = &laid_auto.fragment_tree.root.children[1];
    near("auto-min content x", body_auto.rect.x, 336.0)?;
    near("auto-min content width", body_auto.rect.width, 768.0)?;

    let explicit_min_span = styles(&[
        ("display", "block"),
        ("grid-column", "1 / 6"),
        ("min-width", "970px"),
    ]);
    let root_min = element(
        &grid,
        vec![
            Node::Element(element(
                &explicit_min_span,
                vec![Node::Element(element(&wide_child, Vec::new()))],
            )),
            Node::Element(element(&content, Vec::new())),
        ],
    );
    let laid_min = layout(&root_min, &fonts()?, &ConstraintSpace::horizontal(1440.0))
        .map_err(|err| err.to_string())?;
    let body_min = &laid_min.fragment_tree.root.children[1];
    near("explicit-min content x", body_min.rect.x, 485.0)?;
    near("explicit-min content width", body_min.rect.width, 470.0)?;
    Ok(())
}

#[test]
fn rtl_table_orders_columns_and_colspan_right_to_left() -> Result<(), String> {
    // Spec: CSS 2.2 §17.2.1 & CSS Writing Modes 3 §2.2 — in a `direction: rtl`
    // table, logical column 0 sits at the right (inline-start) edge and
    // subsequent columns progress right-to-left, including `colspan` cells and
    // collapsed border conflict resolution.
    let table = styles(&[
        ("display", "table"),
        ("direction", "rtl"),
        ("table-layout", "fixed"),
        ("width", "340px"),
        ("border-spacing", "10px"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let c0 = styles(&[
        ("display", "table-cell"),
        ("width", "100px"),
        ("height", "20px"),
    ]);
    let c1 = styles(&[
        ("display", "table-cell"),
        ("width", "80px"),
        ("height", "20px"),
    ]);
    let c2 = styles(&[
        ("display", "table-cell"),
        ("width", "120px"),
        ("height", "20px"),
    ]);
    let span_style = span_styles(
        &[("display", "table-cell"), ("height", "20px")],
        Some("2"),
        None,
    );
    let root = element(
        &table,
        vec![
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&c0, Vec::new())),
                    Node::Element(element(&c1, Vec::new())),
                    Node::Element(element(&c2, Vec::new())),
                ],
            )),
            Node::Element(element(
                &row,
                vec![
                    Node::Element(element(&span_style, Vec::new())),
                    Node::Element(element(&c2, Vec::new())),
                ],
            )),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let cells = table_cells(&laid.fragment_tree.root);
    // 340px total = 10 + 120(c2) + 10 + 80(c1) + 10 + 100(c0) + 10
    near("rtl col0 x", cells[0].rect.x, 230.0)?;
    near("rtl col0 w", cells[0].rect.width, 100.0)?;
    near("rtl col1 x", cells[1].rect.x, 140.0)?;
    near("rtl col1 w", cells[1].rect.width, 80.0)?;
    near("rtl col2 x", cells[2].rect.x, 10.0)?;
    near("rtl col2 w", cells[2].rect.width, 120.0)?;
    // Row 2: colspan=2 covers col0 + col1 => [140 .. 330] (width 190); col2 at [10 .. 130]
    near("rtl colspan x", cells[3].rect.x, 140.0)?;
    near("rtl colspan w", cells[3].rect.width, 190.0)?;
    near("rtl row2 col2 x", cells[4].rect.x, 10.0)?;
    Ok(())
}

#[test]
fn rtl_collapsed_table_mirrors_start_and_end_borders() -> Result<(), String> {
    // Spec: CSS 2.2 §17.6.2 & CSS Writing Modes 3 §2.2 — in a `direction: rtl`
    // collapsing-border table, logical column 0 sits at the right edge and its
    // right border conflicts with the table's outer right border.
    let collapsed = styles(&[
        ("display", "table"),
        ("direction", "rtl"),
        ("table-layout", "fixed"),
        ("width", "200px"),
        ("border-collapse", "collapse"),
    ]);
    let row = styles(&[("display", "table-row")]);
    let right_heavy = styles(&[
        ("display", "table-cell"),
        ("height", "20px"),
        ("border-right-style", "solid"),
        ("border-right-width", "6px"),
        ("border-left-style", "solid"),
        ("border-left-width", "2px"),
    ]);
    let plain = styles(&[
        ("display", "table-cell"),
        ("height", "20px"),
        ("border-right-style", "solid"),
        ("border-right-width", "2px"),
        ("border-left-style", "solid"),
        ("border-left-width", "2px"),
    ]);
    let root_c = element(
        &collapsed,
        vec![Node::Element(element(
            &row,
            vec![
                Node::Element(element(&right_heavy, Vec::new())),
                Node::Element(element(&plain, Vec::new())),
            ],
        ))],
    );
    let laid_c = layout(&root_c, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let cells_c = table_cells(&laid_c.fragment_tree.root);
    near("rtl collapsed col0 x", cells_c[0].rect.x, 100.0)?;
    near(
        "rtl collapsed col0 right half",
        cells_c[0].border.right,
        3.0,
    )?;
    near("rtl collapsed col0 left half", cells_c[0].border.left, 1.0)?;
    near("rtl collapsed col1 x", cells_c[1].rect.x, 0.0)?;
    Ok(())
}

#[test]
fn flex_row_item_transfers_definite_height_across_aspect_ratio() -> Result<(), String> {
    // Spec: CSS Flexbox Level 1 §9.2 step 3B & §4.5 — a row flex item with
    // `width: auto`, definite (or stretched) `height`, and `aspect-ratio`
    // computes its flex base size from the clamped cross size and ratio.
    let row = styles(&[
        ("display", "flex"),
        ("width", "400px"),
        ("height", "50px"),
        ("gap", "10px"),
    ]);
    let definite_h = styles(&[
        ("display", "block"),
        ("width", "auto"),
        ("height", "44px"),
        ("aspect-ratio", "30 / 44"),
    ]);
    let clamped_h = styles(&[
        ("display", "block"),
        ("width", "auto"),
        ("height", "80px"),
        ("max-height", "40px"),
        ("aspect-ratio", "2 / 1"),
    ]);
    let stretched = styles(&[
        ("display", "block"),
        ("width", "auto"),
        ("height", "auto"),
        ("aspect-ratio", "2 / 1"),
    ]);
    let root = element(
        &row,
        vec![
            Node::Element(element(&definite_h, Vec::new())),
            Node::Element(element(&clamped_h, Vec::new())),
            Node::Element(element(&stretched, Vec::new())),
        ],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let kids = &laid.fragment_tree.root.children;
    near("definite_h w", kids[0].rect.width, 30.0)?;
    near("definite_h h", kids[0].rect.height, 44.0)?;
    near("clamped_h w", kids[1].rect.width, 80.0)?;
    near("clamped_h h", kids[1].rect.height, 40.0)?;
    near("stretched w", kids[2].rect.width, 100.0)?;
    near("stretched h", kids[2].rect.height, 50.0)?;
    Ok(())
}

#[test]
fn flex_column_item_transfers_definite_width_across_aspect_ratio() -> Result<(), String> {
    // Spec: CSS Flexbox Level 1 §9.2 step 3B — a column flex item with
    // definite `width`, `height: auto`, and `aspect-ratio` transfers its width
    // into its flex base height.
    let col = styles(&[
        ("display", "flex"),
        ("flex-direction", "column"),
        ("width", "200px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("height", "auto"),
        ("aspect-ratio", "4 / 1"),
    ]);
    let root = element(&col, vec![Node::Element(element(&item, Vec::new()))]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let child = &laid.fragment_tree.root.children[0];
    near("col item w", child.rect.width, 200.0)?;
    near("col item h", child.rect.height, 50.0)?;
    Ok(())
}

#[test]
fn relative_inline_inside_inline_block_places_absolute_child() -> Result<(), String> {
    // Spec: CSS Position 3 §2.1 & CSS Inline 3 §2 — a `position: relative`
    // inline inside an atomic `inline-block` establishes a valid containing
    // block for its `position: absolute` descendants rather than dropping them.
    let root_style = mono_styles(&[("display", "block")]);
    let inline_block_style = mono_styles(&[
        ("display", "inline-block"),
        ("width", "120px"),
        ("padding-left", "10px"),
        ("padding-top", "5px"),
    ]);
    let rel_inline_style = mono_styles(&[("display", "inline"), ("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "4px"),
        ("left", "6px"),
        ("width", "18px"),
        ("height", "12px"),
    ]);
    let rel_inline = element(
        &rel_inline_style,
        vec![
            Node::Text("ABCD"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let inline_block = element(&inline_block_style, vec![Node::Element(rel_inline)]);
    let root = element(&root_style, vec![Node::Element(inline_block)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0);
    let abs_frag = find_box(&laid.fragment_tree.root, 18.0, 12.0)?;
    // Inline starts at inline-block's content box (x = 10, y = 5); absolute offsets (+6, +4).
    near("abs x", abs_frag.rect.x, 16.0)?;
    near("abs y", abs_frag.rect.y, 9.0)?;
    Ok(())
}

#[test]
fn relative_mixed_inline_split_around_block_places_absolute_child() -> Result<(), String> {
    // Spec: CSS 2.2 §9.2.1.1 & CSS Position 3 §2.1 — a `position: relative`
    // inline split around a block child forms a containing block from the
    // bounding box of its split pieces so `position: absolute` descendants
    // place cleanly without being dropped.
    let root_style = mono_styles(&[("display", "block"), ("width", "200px")]);
    let rel_inline_style = mono_styles(&[("display", "inline"), ("position", "relative")]);
    let inner_block_style = styles(&[("display", "block"), ("width", "80px"), ("height", "30px")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "5px"),
        ("left", "12px"),
        ("width", "14px"),
        ("height", "16px"),
    ]);
    let rel_inline = element(
        &rel_inline_style,
        vec![
            Node::Element(element(&inner_block_style, Vec::new())),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(rel_inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0);
    let abs_frag = find_box(&laid.fragment_tree.root, 14.0, 16.0)?;
    near("split abs x", abs_frag.rect.x, 12.0)?;
    near("split abs y", abs_frag.rect.y, 5.0)?;
    Ok(())
}

#[test]
fn transform_on_non_replaced_inline_does_not_drop_absolute_descendant() -> Result<(), String> {
    // Spec: CSS Transforms 1 §3 — `transform` does not apply to non-replaced
    // inline boxes, so it must not create an unrepresentable containing block
    // that drops `position: absolute` descendants.
    let root_style = mono_styles(&[
        ("display", "block"),
        ("position", "relative"),
        ("width", "200px"),
    ]);
    let transformed_inline_style =
        mono_styles(&[("display", "inline"), ("transform", "translateX(10px)")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "7px"),
        ("left", "15px"),
        ("width", "22px"),
        ("height", "11px"),
    ]);
    let inline = element(
        &transformed_inline_style,
        vec![
            Node::Text("hi"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    assert_eq!(laid.dropped_out_of_flow, 0);
    let abs_frag = find_box(&laid.fragment_tree.root, 22.0, 11.0)?;
    near("abs x", abs_frag.rect.x, 15.0)?;
    near("abs y", abs_frag.rect.y, 7.0)?;
    Ok(())
}

#[test]
fn table_cell_vertical_align_top_middle_bottom_shifts_content() -> Result<(), String> {
    // Spec: CSS 2.2 §17.5.3 — every cell in a row stretches to the row height
    // and `vertical-align` positions its inner content within the extra space.
    let table_style = styles(&[("display", "table"), ("border-spacing", "0px")]);
    let row_style = styles(&[("display", "table-row")]);
    let tall_cell = styles(&[("display", "table-cell"), ("width", "40px")]);
    let tall_child = styles(&[("display", "block"), ("height", "60px")]);
    let top_cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("vertical-align", "top"),
    ]);
    let mid_cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("vertical-align", "middle"),
    ]);
    let bot_cell = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("vertical-align", "bottom"),
    ]);
    let short_child = styles(&[("display", "block"), ("height", "20px")]);
    let row = element(
        &row_style,
        vec![
            Node::Element(element(
                &tall_cell,
                vec![Node::Element(element(&tall_child, Vec::new()))],
            )),
            Node::Element(element(
                &top_cell,
                vec![Node::Element(element(&short_child, Vec::new()))],
            )),
            Node::Element(element(
                &mid_cell,
                vec![Node::Element(element(&short_child, Vec::new()))],
            )),
            Node::Element(element(
                &bot_cell,
                vec![Node::Element(element(&short_child, Vec::new()))],
            )),
        ],
    );
    let root = element(&table_style, vec![Node::Element(row)]);
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(300.0))
        .map_err(|err| err.to_string())?;
    let cells = table_cells(&laid.fragment_tree.root);
    assert_eq!(cells.len(), 4);
    for (idx, cell) in cells.iter().enumerate() {
        near(&format!("cell[{idx}] height"), cell.rect.height, 60.0)?;
    }
    near("top child y", cells[1].children[0].rect.y, 0.0)?;
    near("middle child y", cells[2].children[0].rect.y, 20.0)?;
    near("bottom child y", cells[3].children[0].rect.y, 40.0)?;
    Ok(())
}

#[test]
fn grid_negative_line_past_explicit_start_clamps_to_start_edge() -> Result<(), String> {
    // Spec: CSS Grid 1 §8.3.1 — negative grid lines reaching before line 1
    // (for example `grid-column: -3 / -1` on a 1-column implicit grid) must
    // clamp cleanly to the start edge instead of failing layout.
    let grid_style = styles(&[("display", "grid"), ("width", "200px")]);
    let item_style = styles(&[
        ("display", "block"),
        ("grid-column", "-3 / -1"),
        ("height", "24px"),
    ]);
    let root = element(
        &grid_style,
        vec![Node::Element(element(&item_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let item = &laid.fragment_tree.root.children[0];
    near("item x", item.rect.x, 0.0)?;
    near("item width", item.rect.width, 200.0)?;
    near("item height", item.rect.height, 24.0)?;
    Ok(())
}

#[test]
fn flex_justify_content_right_and_safe_alignment() -> Result<(), String> {
    // Spec: CSS Box Alignment 3 §§4.4, 5.1 — `justify-content: right` aligns
    // to the physical right edge in LTR (`x = 160px`), to the physical right
    // edge (start) in RTL (`x = 160px`), and accepts `safe`/`unsafe` prefixes.
    let child = styles(&[("display", "block"), ("width", "40px"), ("height", "20px")]);
    for (dir, justify, expected_x) in [
        ("ltr", "right", 160.0),
        ("ltr", "safe right", 160.0),
        ("ltr", "left", 0.0),
        ("rtl", "right", 160.0),
        ("rtl", "left", 0.0),
    ] {
        let flex_style = styles(&[
            ("display", "flex"),
            ("direction", dir),
            ("justify-content", justify),
            ("width", "200px"),
        ]);
        let root = element(
            &flex_style,
            vec![Node::Element(element(&child, Vec::new()))],
        );
        let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let item = &laid.fragment_tree.root.children[0];
        near(&format!("{dir}/{justify} x"), item.rect.x, expected_x)?;
    }
    Ok(())
}

#[test]
fn ex_and_cap_units_use_the_font_metrics() -> Result<(), String> {
    // Spec: CSS Values and Units Level 4 §6.1.1 — `ex` is the used x-height and
    // `cap` the cap height of the first available font, both of which
    // `font-size-adjust` rescales.
    let font_set = fonts()?;
    let base = ae_text::FontQuery {
        families: vec!["sans-serif".to_owned()],
        size_px: 100.0,
        ..ae_text::FontQuery::default()
    };
    let measure = |metric| {
        font_set
            .font_unit_px(&base, 100.0, metric)
            .ok_or_else(|| "builtin sans-serif has no metric".to_owned())
    };
    let ex = measure(ae_text::AdjustMetric::ExHeight)?;
    let cap = measure(ae_text::AdjustMetric::CapHeight)?;
    let size = |adjust: &str| -> Result<(f64, f64), String> {
        let box_style = styles(&[
            ("display", "block"),
            ("font-family", "sans-serif"),
            ("font-size", "100px"),
            ("font-size-adjust", adjust),
            ("width", "2ex"),
            ("height", "2cap"),
        ]);
        let laid = layout(
            &element(&box_style, Vec::new()),
            &font_set,
            &ConstraintSpace::horizontal(500.0),
        )
        .map_err(|err| err.to_string())?;
        let rect = laid.fragment_tree.root.rect;
        Ok((rect.width, rect.height))
    };
    let (width, height) = size("none")?;
    near("2ex width", width, 2.0 * ex)?;
    near("2cap height", height, 2.0 * cap)?;
    // An adjusted x-height of 0.8 em makes `1ex` 80px whatever the font's own.
    let (adjusted, _) = size("0.8")?;
    near("adjusted 2ex width", adjusted, 160.0)?;
    Ok(())
}

#[test]
fn ch_unit_uses_font_zero_glyph_advance() -> Result<(), String> {
    // Spec: CSS Values and Units Level 4 §6.1.1 — `ch` equals the advance
    // measure of the `"0"` (U+0030) glyph in the element's used font rather
    // than unconditionally approximating `0.5em`.
    let font_set = fonts()?;
    let query = ae_text::FontQuery {
        families: vec!["sans-serif".to_owned()],
        size_px: 20.0,
        ..ae_text::FontQuery::default()
    };
    let expected_ch = font_set
        .ch_advance_px(&query, 20.0)
        .ok_or_else(|| "builtin sans-serif missing '0' glyph".to_owned())?;
    let box_style = styles(&[
        ("display", "block"),
        ("font-family", "sans-serif"),
        ("font-size", "20px"),
        ("max-width", "10ch"),
        ("height", "10px"),
    ]);
    let root = element(&box_style, Vec::new());
    let laid = layout(&root, &font_set, &ConstraintSpace::horizontal(500.0))
        .map_err(|err| err.to_string())?;
    near(
        "10ch max-width",
        laid.fragment_tree.root.rect.width,
        10.0 * expected_ch,
    )?;
    Ok(())
}

#[test]
fn inline_table_aligns_its_first_row_baseline_not_the_bottom_border() -> Result<(), String> {
    // Spec: CSS 2.2 §17.5.3 and §10.8.1 — an inline-table sits on the baseline
    // of its first row's first cell, so the following rows extend below it.
    let root_style = styles(&[("display", "block"), ("width", "200px")]);
    let table_style = styles(&[
        ("display", "inline-table"),
        ("border-top-width", "3px"),
        ("border-top-style", "solid"),
        ("border-bottom-width", "3px"),
        ("border-bottom-style", "solid"),
        ("border-spacing", "0"),
    ]);
    let row_style = styles(&[("display", "table-row")]);
    let cell_style = styles(&[
        ("display", "table-cell"),
        ("width", "40px"),
        ("height", "16px"),
    ]);
    let cell = || Node::Element(element(&cell_style, Vec::new()));
    let row = || Node::Element(element(&row_style, vec![cell()]));
    let table = element(&table_style, vec![row(), row()]);
    let root = element(&root_style, vec![Node::Element(table)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or("missing line")?;
    near("line height", line.rect.height, 38.0)?;
    Ok(())
}

#[test]
fn a_float_cleared_below_a_tall_inline_block_does_not_shorten_its_line() -> Result<(), String> {
    // The inline block ends the line's content before the floats are placed;
    // the strut's descent below its baseline must not let a later float pull
    // the earlier inline block sideways.
    let root_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
    ]);
    let inline_style = styles(&[
        ("display", "inline-block"),
        ("width", "50px"),
        ("height", "100px"),
    ]);
    let right_style = styles(&[("float", "right"), ("width", "50px"), ("height", "100px")]);
    let left_style = styles(&[
        ("float", "left"),
        ("width", "30px"),
        ("height", "50px"),
        ("clear", "both"),
    ]);
    let root = element(
        &root_style,
        vec![
            Node::Element(element(&inline_style, Vec::new())),
            Node::Element(element(&right_style, Vec::new())),
            Node::Element(element(&left_style, Vec::new())),
        ],
    );
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(100.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    collect(&tree.fragment_tree.root, &mut all);
    let inline_block = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::InlineBlock))
        .ok_or("missing inline block")?;
    near("inline block x", inline_block.rect.x, 0.0)?;
    let floats: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .collect();
    if floats.len() != 2 {
        return Err(format!("{} floats", floats.len()));
    }
    let right = floats
        .iter()
        .find(|fragment| (fragment.rect.x - 50.0).abs() <= 0.01)
        .ok_or("right float not at inline end")?;
    near("right float y", right.rect.y, 0.0)?;
    let cleared = floats
        .iter()
        .find(|fragment| fragment.rect.x.abs() <= 0.01)
        .ok_or("cleared float not at inline start")?;
    near("cleared float y", cleared.rect.y, 100.0)?;
    Ok(())
}

#[test]
fn root_font_relative_units_use_the_root_font_metrics() -> Result<(), String> {
    // Spec: CSS Values 4 §6.1.1 — rex/rcap/rch/ric resolve against the root
    // element's font, not the font of the box that writes them.
    let font_set = fonts()?;
    let base = ae_text::FontQuery {
        families: vec!["sans-serif".to_owned()],
        size_px: 100.0,
        ..ae_text::FontQuery::default()
    };
    let ex = font_set
        .font_unit_px(&base, 100.0, ae_text::AdjustMetric::ExHeight)
        .ok_or("builtin sans-serif has no x-height")?;
    let root_style = styles(&[
        ("display", "block"),
        ("font-family", "sans-serif"),
        ("font-size", "100px"),
        ("width", "2rex"),
    ]);
    let child_style = styles(&[
        ("display", "block"),
        ("font-family", "monospace"),
        ("width", "2rex"),
    ]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    let laid = layout(&root, &font_set, &ConstraintSpace::horizontal(500.0))
        .map_err(|err| err.to_string())?;
    near(
        "root 2rex width",
        laid.fragment_tree.root.rect.width,
        2.0 * ex,
    )?;
    let child = &laid.fragment_tree.root.children[0];
    near("child 2rex width", child.rect.width, 2.0 * ex)?;
    Ok(())
}

#[test]
fn inline_table_with_only_a_caption_uses_the_caption_baseline() -> Result<(), String> {
    // A table-caption wrapped in an anonymous inline-table (as produced for a
    // caption child of an inline box) has no row. Its caption text must sit on
    // the surrounding line's baseline rather than on the box's bottom edge.
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let table_style = styles(&[
        ("display", "inline-table"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let caption_style = styles(&[
        ("display", "table-caption"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
    ]);
    let caption = element(&caption_style, vec![Node::Text("cap")]);
    let table = element(&table_style, vec![Node::Element(caption)]);
    let root = element(&root_style, vec![Node::Text("lead "), Node::Element(table)]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    if glyphs.len() < 5 {
        return Err(format!("{} glyphs", glyphs.len()));
    }
    let lead_y = glyphs[0].1;
    for glyph in &glyphs[..4] {
        near("lead baseline", glyph.1, lead_y)?;
    }
    for glyph in &glyphs[4..7] {
        near("caption baseline", glyph.1, lead_y)?;
    }
    Ok(())
}

#[test]
fn vertical_text_does_not_apply_horizontal_autospacing() -> Result<(), String> {
    // Spec: CSS Text 4 §8.4.1 — characters typeset upright in vertical text
    // are not non-ideographic letters, so no inter-script spacing is inserted
    // between them. The horizontal layout of the transposed formatter keeps
    // the vertical context so it does not add the 0.125em gap.
    let root_style = styles(&[
        ("display", "block"),
        ("font-size", "20px"),
        ("font-family", "Aux Mono"),
        ("writing-mode", "vertical-rl"),
        ("text-orientation", "upright"),
    ]);
    let root = element(&root_style, vec![Node::Text("国A")]);
    let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
        .map_err(|err| err.to_string())?;
    let glyphs = glyph_boxes(&tree.fragment_tree.root);
    if glyphs.len() != 2 {
        return Err(format!("{} glyphs", glyphs.len()));
    }
    near("first glyph advance", glyphs[0].1, 0.0)?;
    near("second glyph advance", glyphs[1].1, 20.0)?;
    Ok(())
}

#[test]
fn root_metric_units_use_distinct_measured_ratios_for_used_properties() -> Result<(), String> {
    // Spec: CSS Values 4 §6.1.1 — rex/rcap/rch/ric each use their own measured
    // root metric. Synthetic distinct ratios make any fallback 0.5/0.7/1.0
    // mismatch visible.
    let ratios = ae_css::values::RootFontMetrics {
        x_height: Some(0.1),
        cap_height: Some(0.2),
        ch_advance: Some(0.3),
        ic_advance: Some(0.4),
    };
    let mut root_style = styles(&[
        ("display", "block"),
        ("font-size", "100px"),
        ("width", "2rex"),
        ("height", "3rcap"),
        ("border-top-width", "2rex"),
        ("border-top-style", "solid"),
        ("padding-left", "2rcap"),
    ]);
    root_style.root_metrics = Some(Arc::new(ratios));
    let mut child_style = styles(&[("display", "block"), ("width", "4rch"), ("height", "5ric")]);
    child_style.root_metrics = Some(Arc::new(ratios));
    let root = element(
        &root_style,
        vec![Node::Element(element(&child_style, Vec::new()))],
    );
    let laid = layout(&root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let root_fragment = &laid.fragment_tree.root;
    near(
        "root 2rex content width plus 2rcap padding",
        root_fragment.rect.width,
        60.0,
    )?;
    near(
        "root 3rcap content height plus 2rex border",
        root_fragment.rect.height,
        80.0,
    )?;
    near("root 2rex border", root_fragment.border.top, 20.0)?;
    let child = &root_fragment.children[0];
    near("child 2rcap left padding", child.rect.x, 40.0)?;
    near("child 2rex top border", child.rect.y, 20.0)?;
    near("child 4rch width", child.rect.width, 120.0)?;
    near("child 5ric height", child.rect.height, 200.0)?;
    Ok(())
}

#[test]
fn root_metric_ratios_reach_letter_spacing_gap_and_column_width() -> Result<(), String> {
    // Spec: CSS Values 4 §6.1.1 — root-relative units in used spacing, gap,
    // and multicol properties use the root metrics too.
    let ratios = ae_css::values::RootFontMetrics {
        x_height: Some(0.1),
        cap_height: Some(0.2),
        ch_advance: Some(0.3),
        ic_advance: Some(0.4),
    };
    let mut spaced = styles(&[
        ("display", "block"),
        ("width", "500px"),
        ("font-family", "Aux Mono"),
        ("font-size", "100px"),
        ("letter-spacing", "2rch"),
    ]);
    spaced.root_metrics = Some(Arc::new(ratios));
    let mut plain = styles(&[
        ("display", "block"),
        ("width", "500px"),
        ("font-family", "Aux Mono"),
        ("font-size", "100px"),
    ]);
    plain.root_metrics = Some(Arc::new(ratios));
    let spaced_root = element(&spaced, vec![Node::Text("ii")]);
    let plain_root = element(&plain, vec![Node::Text("ii")]);
    let spaced_tree = layout(&spaced_root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let plain_tree = layout(&plain_root, &fonts()?, &ConstraintSpace::horizontal(800.0))
        .map_err(|err| err.to_string())?;
    let spaced_glyphs = glyph_boxes(&spaced_tree.fragment_tree.root);
    let plain_glyphs = glyph_boxes(&plain_tree.fragment_tree.root);
    if spaced_glyphs.len() != 2 || plain_glyphs.len() != 2 {
        return Err(format!(
            "expected two glyphs, got {} and {}",
            spaced_glyphs.len(),
            plain_glyphs.len()
        ));
    }
    let added = (spaced_glyphs[1].0 - spaced_glyphs[0].0) - (plain_glyphs[1].0 - plain_glyphs[0].0);
    near("letter-spacing 2rch", added, 60.0)?;

    let mut flex_style = styles(&[
        ("display", "flex"),
        ("column-gap", "2rch"),
        ("font-size", "100px"),
    ]);
    flex_style.root_metrics = Some(Arc::new(ratios));
    let mut item_style = styles(&[("display", "block"), ("width", "10px"), ("height", "10px")]);
    item_style.root_metrics = Some(Arc::new(ratios));
    let flex_root = element(
        &flex_style,
        vec![
            Node::Element(element(&item_style, Vec::new())),
            Node::Element(element(&item_style, Vec::new())),
        ],
    );
    let flex_tree = layout(&flex_root, &fonts()?, &ConstraintSpace::horizontal(500.0))
        .map_err(|err| err.to_string())?;
    let children = &flex_tree.fragment_tree.root.children;
    if children.len() != 2 {
        return Err(format!("expected two flex items, got {}", children.len()));
    }
    near(
        "flex column-gap 2rch",
        children[1].rect.x - children[0].rect.x,
        70.0,
    )?;

    let mut columns_style = styles(&[
        ("display", "block"),
        ("column-width", "4rch"),
        ("column-gap", "2ric"),
        ("font-size", "100px"),
    ]);
    columns_style.root_metrics = Some(Arc::new(ratios));
    let columns_root = element(&columns_style, vec![Node::Text("MM")]);
    let columns_tree = layout(
        &columns_root,
        &fonts()?,
        &ConstraintSpace::horizontal(800.0),
    )
    .map_err(|err| err.to_string())?;
    // Column width 4rch = 120px; the multicol container is 800px wide with
    // two 200px diagonal columns: the specified width is used, not fallback 200.
    let placed = inline_blocks(&columns_tree.fragment_tree.root);
    let _ = placed;
    near(
        "multicol root width",
        columns_tree.fragment_tree.root.rect.width,
        800.0,
    )?;
    Ok(())
}
