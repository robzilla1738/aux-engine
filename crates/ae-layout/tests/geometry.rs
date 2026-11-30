//! Exact fragment geometry for blocks, inlines, and floats.
//!
//! These are engine tests, not WPT or CSS 2.2 reftest runs.

use std::collections::HashMap;

use ae_css::parse_component_values_str;
use ae_layout::{
    BreakToken, ConstraintSpace, ElementNode, Fragment, FragmentKind, LayoutError, Node, layout,
    layout_with_break,
};
use ae_style::computed::{ComputedStyle, compute_value};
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
fn flex_is_unsupported() -> Result<(), String> {
    let root_style = styles(&[("display", "flex")]);
    let root = element(&root_style, Vec::new());
    match layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0)) {
        Err(LayoutError::Unsupported { property, .. }) if property == "display" => Ok(()),
        Err(err) => Err(err.to_string()),
        Ok(_) => Err("flex produced a fragment".to_owned()),
    }
}
