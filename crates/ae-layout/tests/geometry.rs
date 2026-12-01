//! Exact fragment geometry for blocks, inlines, floats, flex, grid, and tables.
//!
//! These are engine tests, not WPT or Chromium reftest runs.

use std::collections::HashMap;
use std::rc::Rc;

use ae_css::parse_component_values_str;
use ae_css::stylesheet::Stylesheet;
use ae_css::{LengthPercentage, LengthUnit, MediaEnvironment};
use ae_layout::{
    BreakToken, ConstraintSpace, ElementNode, Fragment, FragmentKind, Node, layout,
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
