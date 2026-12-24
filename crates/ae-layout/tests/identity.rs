//! Fragment identity: every element box names the DOM element that generated it.
//!
//! The render identity bridge is [`ae_layout::Fragment::node`] filled from
//! [`ae_layout::ElementNode::node`]. This file proves the two ends of the contract on
//! synthetic layout nodes whose slots the test owns, one formatter at a time. The
//! DOM-backed counterpart lives in `ae-runtime`'s `layout_tree` tests, where the arena's
//! pre-order slot list is the expectation.

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_layout::{
    ConstraintSpace, ElementNode, Fragment, FragmentKind, Node, layout, layout_with_break,
};
use ae_style::computed::{ComputedStyle, compute_value};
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

fn slot(index: u32) -> NodeSlot {
    NodeSlot::new(index, 1)
}

/// An element box with an originating slot.
fn owned<'a>(
    name: &'a str,
    style: &'a ComputedStyle,
    node: Option<NodeSlot>,
    children: Vec<Node<'a>>,
) -> ElementNode<'a> {
    ElementNode {
        name,
        style,
        node,
        first_line: None,
        marker: None,
        children,
    }
}

fn preorder<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    out.push(fragment);
    for child in &fragment.children {
        preorder(child, out);
    }
}

fn laid(root: &ElementNode<'_>) -> Result<Vec<Fragment>, String> {
    let result = layout(root, &fonts()?, &ConstraintSpace::horizontal(400.0))
        .map_err(|err| err.to_string())?;
    let mut all = Vec::new();
    preorder(&result.fragment_tree.root, &mut all);
    Ok(all.into_iter().cloned().collect())
}

/// Every element box kind carries the slot; text runs name their owning element,
/// and layout-generated boxes never claim one.
#[test]
fn element_boxes_carry_their_slot() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let block_style = styles(&[("display", "block"), ("height", "10px")]);
    let float_style = styles(&[
        ("display", "block"),
        ("float", "left"),
        ("width", "50px"),
        ("height", "10px"),
    ]);
    let cell_style = styles(&[("display", "table-cell"), ("width", "100px")]);
    let row_style = styles(&[("display", "table-row")]);
    let table_style = styles(&[("display", "table"), ("width", "100px")]);
    let inline_style = styles(&[("display", "inline-block"), ("width", "20px")]);

    let cell = owned("div", &cell_style, Some(slot(7)), vec![Node::Text("cell")]);
    let row = owned("div", &row_style, Some(slot(6)), vec![Node::Element(cell)]);
    let table = owned("div", &table_style, Some(slot(5)), vec![Node::Element(row)]);
    let floated = owned("div", &float_style, Some(slot(4)), vec![]);
    let inline = owned("span", &inline_style, Some(slot(3)), vec![]);
    let para_style = styles(&[("display", "block")]);
    let para = owned(
        "p",
        &para_style,
        Some(slot(2)),
        vec![Node::Text("inline text")],
    );
    let root = owned(
        "html",
        &root_style,
        Some(slot(1)),
        vec![
            Node::Element(para),
            Node::Element(inline),
            Node::Element(floated),
            Node::Element(table),
            Node::Element(owned("div", &block_style, None, vec![])),
        ],
    );

    let all = laid(&root)?;
    for fragment in &all {
        if matches!(
            fragment.kind,
            FragmentKind::AnonymousBlock | FragmentKind::Line | FragmentKind::MathRule
        ) {
            assert!(
                fragment.node.is_none(),
                "generated fragment must not claim an element: {:?}",
                fragment.kind
            );
        }
    }

    let nodes: Vec<Option<NodeSlot>> = all
        .iter()
        .filter(|fragment| !matches!(fragment.kind, FragmentKind::Text) && fragment.node.is_some())
        .map(|fragment| fragment.node)
        .collect();
    // A float is appended after the in-flow boxes of its block, so the fragment pre-order
    // is not the element pre-order. This is exactly why the identity must travel on the
    // fragment: zipping a DOM walk against a fragment walk would misattribute the float.
    assert_eq!(
        nodes,
        [
            Some(slot(1)),
            Some(slot(2)),
            Some(slot(3)),
            Some(slot(5)),
            Some(slot(6)),
            Some(slot(7)),
            Some(slot(4))
        ],
        "element boxes in fragment pre-order"
    );

    // The last child is an element node the caller could not attribute to a DOM node
    // (an anonymous box the caller built itself); its box is still a `Block` and stays
    // anonymous. Pure inline content generates no anonymous block here, so it is the only
    // one.
    let synthetic: Vec<&Fragment> = all
        .iter()
        .filter(|fragment| fragment.kind == FragmentKind::Block && fragment.node.is_none())
        .collect();
    assert_eq!(
        synthetic.len(),
        1,
        "the one unattributed element box stays anonymous"
    );

    let text_nodes: Vec<Option<NodeSlot>> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .map(|fragment| fragment.node)
        .collect();
    assert_eq!(
        text_nodes,
        [Some(slot(2)), Some(slot(7))],
        "text runs name the element that owns their character data"
    );
    Ok(())
}

/// Anonymous table wrappers, `display: none`, and vertical writing mode boxes.
#[test]
fn synthetic_boxes_and_vertical_modes() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let hidden_style = styles(&[("display", "none")]);
    let vertical_style = styles(&[("display", "block"), ("writing-mode", "vertical-rl")]);
    let para_style = styles(&[("display", "block")]);
    let hidden = owned("div", &hidden_style, Some(slot(2)), vec![]);
    let vertical = owned(
        "div",
        &vertical_style,
        Some(slot(3)),
        vec![Node::Text("vertical")],
    );
    let para = owned("p", &para_style, Some(slot(4)), vec![Node::Text("plain")]);
    let root = owned(
        "html",
        &root_style,
        Some(slot(1)),
        vec![
            Node::Element(hidden),
            Node::Element(vertical),
            Node::Element(para),
        ],
    );

    let all = laid(&root)?;
    let identity: Vec<(FragmentKind, Option<NodeSlot>)> = all
        .iter()
        .filter(|fragment| !matches!(fragment.kind, FragmentKind::Text) && fragment.node.is_some())
        .map(|fragment| (fragment.kind.clone(), fragment.node))
        .collect();
    assert_eq!(
        identity,
        [
            (FragmentKind::Block, Some(slot(1))),
            (FragmentKind::Block, Some(slot(3))),
            (FragmentKind::Block, Some(slot(4))),
        ],
        "display: none generates no box; vertical writing mode keeps its slot"
    );
    let text_nodes: Vec<Option<NodeSlot>> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .map(|fragment| fragment.node)
        .collect();
    assert_eq!(
        text_nodes,
        [Some(slot(3)), Some(slot(4))],
        "the transposed text runs keep their owning element"
    );

    // The vertical box is re-materialized from an owned copy of the element tree, so this
    // also proves the slot survives the transposition round trip.
    let vertical_block = all
        .iter()
        .find(|fragment| fragment.kind == FragmentKind::Block && fragment.node == Some(slot(3)))
        .ok_or("missing vertical box")?;
    assert!(
        vertical_block
            .children
            .iter()
            .any(|child| matches!(child.kind, FragmentKind::Line)),
        "vertical content produces a line box"
    );
    Ok(())
}

/// A table wrapper the formatter synthesizes for misparented parts is anonymous.
#[test]
fn anonymous_table_wrapper_is_anonymous() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let cell_style = styles(&[("display", "table-cell"), ("width", "100px")]);
    let row_style = styles(&[("display", "table-row")]);
    let cell = owned("div", &cell_style, Some(slot(3)), vec![Node::Text("cell")]);
    let row = owned("div", &row_style, Some(slot(2)), vec![Node::Element(cell)]);
    // A table row directly inside a block: CSS 2.2 §17.2.1 wraps it in an anonymous
    // table box, which has no originating element.
    let root = owned("html", &root_style, Some(slot(1)), vec![Node::Element(row)]);

    let all = laid(&root)?;
    let wrappers: Vec<&Fragment> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Table))
        .collect();
    assert_eq!(wrappers.len(), 1, "one anonymous table wrapper");
    assert_eq!(wrappers[0].node, None, "the wrapper has no element");
    assert!(
        all.iter()
            .any(|fragment| fragment.kind == FragmentKind::TableRow
                && fragment.node == Some(slot(2))),
        "the row keeps its element"
    );
    assert!(
        all.iter()
            .any(|fragment| fragment.kind == FragmentKind::TableCell
                && fragment.node == Some(slot(3))),
        "the cell keeps its element"
    );
    Ok(())
}

/// A fragmented box keeps its slot in every fragmentainer it produces a box for.
#[test]
fn fragmented_boxes_repeat_the_slot() -> Result<(), String> {
    let root_style = styles(&[("display", "block")]);
    let outer_style = styles(&[("display", "block")]);
    let box_style = styles(&[("display", "block"), ("height", "40px")]);
    let outer = owned(
        "section",
        &outer_style,
        Some(slot(2)),
        vec![
            Node::Element(owned("div", &box_style, Some(slot(3)), vec![])),
            Node::Element(owned("div", &box_style, Some(slot(4)), vec![])),
        ],
    );
    let root = owned(
        "html",
        &root_style,
        Some(slot(1)),
        vec![Node::Element(outer)],
    );
    let mut constraint = ConstraintSpace::horizontal(200.0);
    constraint.fragmentainer_block_size = Some(50.0);
    let fonts = fonts()?;

    let first =
        layout_with_break(&root, &fonts, &constraint, None).map_err(|err| err.to_string())?;
    let token = first
        .break_token
        .clone()
        .ok_or("the box did not fragment")?;
    let second = layout_with_break(&root, &fonts, &constraint, Some(&token))
        .map_err(|err| err.to_string())?;

    // The same element generates one box per fragmentainer; identity is per element, so
    // both pieces name the same slot and the children keep their own.
    let mut first_nodes = Vec::new();
    preorder(&first.fragment_tree.root, &mut first_nodes);
    let first_nodes: Vec<NodeSlot> = first_nodes
        .iter()
        .filter_map(|fragment| fragment.node)
        .collect();
    assert_eq!(
        first_nodes,
        [slot(1), slot(2), slot(3)],
        "first fragmentainer"
    );

    let mut second_nodes = Vec::new();
    preorder(&second.fragment_tree.root, &mut second_nodes);
    let second_nodes: Vec<NodeSlot> = second_nodes
        .iter()
        .filter_map(|fragment| fragment.node)
        .collect();
    assert_eq!(
        second_nodes,
        [slot(1), slot(2), slot(4)],
        "resumed fragmentainer"
    );
    Ok(())
}

/// A slot written by the caller is copied verbatim, including its generation.
#[test]
fn slot_generation_is_preserved() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let child_style = styles(&[("display", "block"), ("height", "5px")]);
    let generation = NodeSlot::new(9, 7);
    let child = owned("div", &child_style, Some(generation), vec![]);
    let root = owned(
        "html",
        &root_style,
        Some(NodeSlot::new(1, 3)),
        vec![Node::Element(child)],
    );

    let all = laid(&root)?;
    assert_eq!(all[0].node, Some(NodeSlot::new(1, 3)), "root slot");
    assert!(
        all.iter().any(|fragment| fragment.node == Some(generation)),
        "child slot with generation 7"
    );
    assert!(
        !all.iter()
            .any(|fragment| fragment.node == Some(NodeSlot::new(9, 0))),
        "the index alone is not the identity"
    );
    Ok(())
}

/// A table row group keeps its own box around its rows with the group
/// element's slot, so a flat row group stays a 3D rendering-context boundary
/// (CSS Transforms 2 §4).
#[test]
fn table_row_group_is_a_box_with_its_element_slot() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let table_style = styles(&[("display", "table"), ("width", "100px")]);
    let group_style = styles(&[("display", "table-row-group")]);
    let row_style = styles(&[("display", "table-row")]);
    let cell_style = styles(&[("display", "table-cell"), ("width", "100px")]);
    let cell = owned("td", &cell_style, Some(slot(5)), vec![Node::Text("x")]);
    let row = owned("tr", &row_style, Some(slot(4)), vec![Node::Element(cell)]);
    let group = owned(
        "tbody",
        &group_style,
        Some(slot(3)),
        vec![Node::Element(row)],
    );
    let table = owned(
        "table",
        &table_style,
        Some(slot(2)),
        vec![Node::Element(group)],
    );
    let root = owned(
        "html",
        &root_style,
        Some(slot(1)),
        vec![Node::Element(table)],
    );
    let all = laid(&root)?;
    let group = all
        .iter()
        .find(|fragment| fragment.kind == FragmentKind::TableRowGroup)
        .ok_or("missing table row group fragment")?;
    assert_eq!(group.node, Some(slot(3)));
    assert!(
        group
            .children
            .iter()
            .any(|child| child.kind == FragmentKind::TableRow && child.node == Some(slot(4)))
    );
    Ok(())
}

/// A non-replaced inline split around a block child keeps one boundary
/// fragment carrying the inline element's slot around that block (CSS 2.2
/// §9.2.1.1, CSS Transforms 2 §4).
#[test]
fn split_inline_wraps_its_block_child_in_a_boundary_fragment() -> Result<(), String> {
    let root_style = styles(&[("display", "block"), ("width", "400px")]);
    let inline_style = styles(&[("display", "inline")]);
    let block_style = styles(&[
        ("display", "block"),
        ("width", "100px"),
        ("height", "100px"),
        ("transform", "rotateX(-90deg)"),
    ]);
    let block = owned("div", &block_style, Some(slot(3)), vec![]);
    let inline = owned(
        "span",
        &inline_style,
        Some(slot(2)),
        vec![Node::Element(block)],
    );
    let root = owned(
        "html",
        &root_style,
        Some(slot(1)),
        vec![Node::Element(inline)],
    );
    let all = laid(&root)?;
    let boundary = all
        .iter()
        .find(|fragment| fragment.kind == FragmentKind::InlineBoundary)
        .ok_or("missing inline boundary fragment")?;
    assert_eq!(boundary.node, Some(slot(2)));
    assert!(
        boundary
            .children
            .iter()
            .any(|child| child.kind == FragmentKind::Block && child.node == Some(slot(3)))
    );
    Ok(())
}
