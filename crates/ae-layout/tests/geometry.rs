//! Exact fragment geometry for blocks, inlines, floats, flex, grid, and tables.
//!
//! These are engine tests, not WPT or Chromium reftest runs.

use std::collections::HashMap;
use std::rc::Rc;

use ae_css::parse_component_values_str;
use ae_css::stylesheet::Stylesheet;
use ae_css::{LengthPercentage, LengthUnit, MediaEnvironment};
use ae_layout::{
    BreakToken, ConstraintSpace, ElementNode, Fragment, FragmentKind, LayoutError, Node, layout,
    layout_with_break,
};
use ae_style::computed::{ComputedStyle, PropertyValue, compute_value};
use ae_style::{StyleResolver, TestTree};
use ae_text::{FontSet, builtin_face};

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
        children,
    }
}

fn named<'a>(name: &'a str, style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
    ElementNode {
        name,
        style,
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
    if text.glyphs[0].glyph_id != 34 || text.glyphs[0].missing {
        return Err("A was missing".to_owned());
    }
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

fn find_box(fragment: &Fragment, width: f64, height: f64) -> Result<&Fragment, String> {
    let mut all = Vec::new();
    collect(fragment, &mut all);
    all.into_iter()
        .find(|item| {
            (item.rect.width - width).abs() <= 0.01 && (item.rect.height - height).abs() <= 0.01
        })
        .ok_or_else(|| format!("missing box {width}x{height}"))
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

#[test]
fn split_relative_inline_containing_block_stays_unsupported() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("word-break", "break-all")]);
    let inline_style = mono_styles(&[("position", "relative"), ("word-break", "break-all")]);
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
            Node::Text("AB"),
            Node::Element(element(&abs_style, Vec::new())),
        ],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(20.0)),
        "position",
        "absolute",
    )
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
fn absolute_auto_offsets_are_unsupported() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("height", "100px")]);
    let abs_style = styles(&[("position", "absolute"), ("top", "0px"), ("height", "10px")]);
    let root = element(
        &root_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    match layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)) {
        Err(LayoutError::Unsupported { property, value })
            if property == "left" && value == "auto" =>
        {
            Ok(())
        }
        other => Err(format!("{other:?}")),
    }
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
fn absolute_static_margin_collapses_through_non_bfc_parent() -> Result<(), String> {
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
    near("abs y", abs.rect.y, 0.0)?;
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
fn absolute_static_adjoins_previous_margin() -> Result<(), String> {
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
    near("abs y", abs.rect.y, 31.0)?;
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
fn absolute_static_after_float_is_unsupported() -> Result<(), String> {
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
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "left",
        "auto",
    )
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
fn absolute_inline_block_static_position_is_unsupported() -> Result<(), String> {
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
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "left",
        "auto",
    )
}

#[test]
fn absolute_flex_grid_and_table_static_position_is_unsupported() -> Result<(), String> {
    let fonts = fonts()?;
    let abs_style = definite_absolute(&[]);
    let cases = [
        styles(&[("display", "flex"), ("height", "40px")]),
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
    ];
    for root_style in cases {
        let root = element(
            &root_style,
            vec![Node::Element(element(&abs_style, Vec::new()))],
        );
        expect_unsupported(
            layout(&root, &fonts, &ConstraintSpace::horizontal(200.0)),
            "left",
            "auto",
        )?;
    }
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
fn absolute_shrink_without_static_position_is_unsupported() -> Result<(), String> {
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
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "left",
        "auto",
    )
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
fn absolute_block_shrink_flex_stays_unsupported() -> Result<(), String> {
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
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "height",
        "auto",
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
    near("line height", tree.fragment_tree.root.rect.height, 23.2)?;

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
    near("root height", laid.fragment_tree.root.rect.height, 24.0)?;
    let tables = kinds(&laid.fragment_tree.root, &FragmentKind::Table);
    if tables.len() != 1 {
        return Err(format!("{} tables", tables.len()));
    }
    near("table width", tables[0].rect.width, 106.0)?;
    near("table height", tables[0].rect.height, 24.0)?;
    near("table x", tables[0].rect.x, 0.0)?;
    near("table y", tables[0].rect.y, 0.0)?;
    let cells = kinds(&laid.fragment_tree.root, &FragmentKind::TableCell);
    if cells.len() != 2 {
        return Err(format!("{} cells", cells.len()));
    }
    near("first x", cells[0].rect.x, 2.0)?;
    near("first y", cells[0].rect.y, 2.0)?;
    near("first width", cells[0].rect.width, 40.0)?;
    near("first height", cells[0].rect.height, 20.0)?;
    near("second x", cells[1].rect.x, 44.0)?;
    near("second y", cells[1].rect.y, 2.0)?;
    near("second width", cells[1].rect.width, 60.0)?;
    near("second height", cells[1].rect.height, 20.0)?;
    Ok(())
}

#[test]
fn misparented_cells_split_around_a_block() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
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
    near("table width", tables[0].rect.width, 106.0)?;
    near("table height", tables[0].rect.height, 24.0)?;
    near("root height", laid.fragment_tree.root.rect.height, 24.0)?;
    Ok(())
}

#[test]
fn misparented_row_and_cell_share_an_anonymous_table() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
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
    near("table width", tables[0].rect.width, 44.0)?;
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

#[test]
fn split_relative_inline_before_a_block_stays_unsupported() -> Result<(), String> {
    let root_style = mono_styles(&[("display", "block"), ("word-break", "break-all")]);
    let inline_style = mono_styles(&[("position", "relative"), ("word-break", "break-all")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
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
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(20.0)),
        "position",
        "absolute",
    )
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

#[test]
fn unknown_line_name_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "80px"),
        ("grid-template-columns", "[a] 40px [b] 40px"),
    ]);
    let item = styles(&[
        ("display", "block"),
        ("grid-column", "missing"),
        ("height", "10px"),
    ]);
    let root = element(&root_style, vec![Node::Element(element(&item, Vec::new()))]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(80.0)),
        "grid-line",
        "name",
    )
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
fn subgrid_on_the_root_computes_to_none() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "grid"),
        ("width", "100px"),
        ("grid-template-columns", "subgrid"),
    ]);
    let item = styles(&[("display", "block"), ("height", "10px")]);
    expect_unsupported(
        layout(
            &element(&root_style, vec![grid_child(&item)]),
            &fonts()?,
            &ConstraintSpace::horizontal(100.0),
        ),
        "grid-template-columns",
        "missing",
    )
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
    expect_unsupported(
        layout(
            &element(&root_style, vec![Node::Element(sub_box)]),
            &fonts()?,
            &ConstraintSpace::horizontal(200.0),
        ),
        "grid-line",
        "name",
    )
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
fn multicol_span_all_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("width", "200px"),
        ("column-count", "2"),
        ("column-span", "all"),
    ]);
    let child = column_child("10px");
    expect_unsupported(
        layout(
            &element(&root_style, repeated(&child, 1)),
            &fonts()?,
            &ConstraintSpace::horizontal(200.0),
        ),
        "column-span",
        "all",
    )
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
    near("sup height", math.rect.height, 24.2)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("base x", texts[0].glyphs[0].x, 0.0)?;
    near("base baseline", texts[0].glyphs[0].y, 20.2)?;
    near("script x", texts[1].glyphs[0].x, 20.0)?;
    near("script baseline", texts[1].glyphs[0].y, 11.2)?;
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
    near("sub height", math.rect.height, 22.8)?;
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
    near("sup baseline", texts[1].glyphs[0].y, 11.2)?;
    near("sub baseline", texts[2].glyphs[0].y, 24.2)?;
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
    near("root height", math.rect.height, 30.2)?;
    let mut texts = Vec::new();
    math_texts(math, &mut texts);
    near("index x", texts[0].glyphs[0].x, 0.0)?;
    near("index baseline", texts[0].glyphs[0].y, 11.2)?;
    near("radicand x", texts[1].glyphs[0].x, 24.0)?;
    let overbar = math
        .children
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::MathRule))
        .ok_or("missing radical rule")?;
    near("overbar x", overbar.rect.x, 14.0)?;
    near("overbar y", overbar.rect.y, 7.0)?;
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
    near("root height", tree.fragment_tree.root.rect.height, 24.2)?;
    let math = math_box(&tree.fragment_tree.root)?;
    near("math x", math.rect.x, 20.0)?;
    near("math y", math.rect.y, 0.0)?;
    let mut texts = Vec::new();
    math_texts(&tree.fragment_tree.root, &mut texts);
    if texts.len() != 4 {
        return Err(format!("{} text runs", texts.len()));
    }
    near("leading baseline", texts[0].glyphs[0].y, 20.2)?;
    near("base baseline", texts[1].glyphs[0].y, 20.2)?;
    near("script baseline", texts[2].glyphs[0].y, 11.2)?;
    near("trailing x", texts[3].glyphs[0].x, 54.0)?;
    near("trailing baseline", texts[3].glyphs[0].y, 20.2)?;
    Ok(())
}

#[test]
fn math_unsupported_construct_is_explicit() -> Result<(), String> {
    let root_style = math_style("block math");
    let token = math_style("math");
    let under = named(
        "munder",
        &token,
        vec![
            Node::Element(named("mi", &token, vec![Node::Text("x")])),
            Node::Element(named("mo", &token, vec![Node::Text("_")])),
        ],
    );
    let root = named("math", &root_style, vec![Node::Element(under)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "math",
        "munder",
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
