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
    ElementNode { style, children }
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
fn sticky_position_is_unsupported() -> Result<(), String> {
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
fn fixed_in_relative_inline_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let inline_style = styles(&[("position", "relative")]);
    let fixed_style = styles(&[
        ("position", "fixed"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let inline = element(
        &inline_style,
        vec![Node::Element(element(&fixed_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "position",
        "fixed",
    )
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
fn fixed_root_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "fixed"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "100px"),
        ("height", "40px"),
    ]);
    let root = element(&root_style, Vec::new());
    expect_unsupported(
        layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)),
        "position",
        "fixed",
    )
}

#[test]
fn absolute_in_relative_inline_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let inline_style = styles(&[("position", "relative")]);
    let abs_style = styles(&[
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "10px"),
        ("height", "10px"),
    ]);
    let inline = element(
        &inline_style,
        vec![Node::Element(element(&abs_style, Vec::new()))],
    );
    let root = element(&root_style, vec![Node::Element(inline)]);
    match layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)) {
        Err(LayoutError::Unsupported { property, value })
            if property == "position" && value == "absolute" =>
        {
            Ok(())
        }
        other => Err(format!("{other:?}")),
    }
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
fn absolute_in_relative_table_row_is_unsupported() -> Result<(), String> {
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
        ("top", "0px"),
        ("left", "0px"),
        ("width", "10px"),
        ("height", "10px"),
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
    match layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)) {
        Err(LayoutError::Unsupported { property, value })
            if property == "position" && value == "absolute" =>
        {
            Ok(())
        }
        other => Err(format!("{other:?}")),
    }
}

#[test]
fn absolute_root_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[
        ("display", "block"),
        ("position", "absolute"),
        ("top", "0px"),
        ("left", "0px"),
        ("width", "100px"),
        ("height", "40px"),
    ]);
    let root = element(&root_style, Vec::new());
    match layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)) {
        Err(LayoutError::Unsupported { property, value })
            if property == "position" && value == "absolute" =>
        {
            Ok(())
        }
        other => Err(format!("{other:?}")),
    }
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
