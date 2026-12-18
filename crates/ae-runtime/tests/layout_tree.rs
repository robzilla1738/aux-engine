//! DOM to box-tree projection over real `ae_dom` documents and real `ae_layout` runs.
//!
//! Every document here is parsed by the engine's HTML parser, styled by
//! [`ae_render_tree::RenderTree`], projected by [`LayoutArena::build`], and laid out with
//! [`ae_layout::layout`]. Nothing is a synthetic node struct.

use std::error::Error;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::stylesheet::Stylesheet;
use ae_dom::Document;
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentKind, Node};
use ae_render_tree::RenderTree;
use ae_runtime::dom::layout_tree::{LayoutArena, LayoutTreeError};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), Box<dyn Error>>;

fn missing(what: &str) -> std::io::Error {
    std::io::Error::other(what.to_owned())
}

/// One face is enough: the arena shares it across every box of the tree.
fn fonts() -> Result<Arc<FontSet>, Box<dyn Error>> {
    Ok(Arc::new(FontSet::new(vec![builtin_face()?])))
}

/// Parses `markup`, resolves the cascade (plus `css` as an author sheet), and projects it.
fn built(markup: &str, css: &str) -> Result<(Document, LayoutArena), LayoutTreeError> {
    let mut document = Document::new()?;
    document.set_document_html(markup)?;
    let styles = if css.is_empty() {
        RenderTree::build(&document)
    } else {
        RenderTree::build_with_sheets(&document, &[Stylesheet::parse(css)])
    };
    let fonts = Arc::new(FontSet::new(vec![
        builtin_face().map_err(|err| LayoutTreeError::Layout(err.into()))?,
    ]));
    let arena = LayoutArena::build(&document, &styles, fonts)?;
    Ok((document, arena))
}

/// Parses `markup` with the user-agent cascade only.
fn arena(markup: &str) -> Result<(Document, LayoutArena), LayoutTreeError> {
    built(markup, "")
}

fn near(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 0.01
}

/// Every fragment of the tree in pre-order.
fn fragments<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    out.push(fragment);
    for child in &fragment.children {
        fragments(child, out);
    }
}

/// Text runs of a borrowed layout view, in tree order.
fn text_runs<'a>(element: &'a ElementNode<'a>, out: &mut Vec<&'a str>) {
    for child in &element.children {
        match child {
            Node::Text(text) => out.push(text),
            Node::Element(nested) => text_runs(nested, out),
        }
    }
}

/// Slots named by a fragment tree's text fragments, in pre-order.
fn text_owner_slots(fragments: &[&Fragment]) -> Vec<NodeSlot> {
    fragments
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .filter_map(|fragment| fragment.node)
        .collect()
}

/// Layout-generated boxes claim no element; every text run names an element.
fn check_fragment_kinds(document: &Document, fragments: &[&Fragment]) {
    for fragment in fragments {
        match fragment.kind {
            FragmentKind::AnonymousBlock | FragmentKind::Line => assert_eq!(
                fragment.node, None,
                "{:?} at {:?} is layout-generated",
                fragment.kind, fragment.rect
            ),
            FragmentKind::Text => assert!(
                fragment
                    .node
                    .is_some_and(|node| document.node_type(node).ok() == Some(1)),
                "a text run names an owning element"
            ),
            _ => {}
        }
    }
}

/// Element names of a borrowed layout view, in pre-order.
fn view_elements<'a>(element: &ElementNode<'a>, out: &mut Vec<&'a str>) {
    out.push(element.name);
    for child in &element.children {
        if let Node::Element(nested) = child {
            view_elements(nested, out);
        }
    }
}

/// CSS Display 3 §5: a flow run-in moves before the following block's first
/// inline content, while its computed-role box becomes inline only in the box tree.
#[test]
fn run_in_moves_before_target_inline_content() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>Run-in header</div><div id=target>Start of block.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; font-weight: bold; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let element_children: Vec<_> = body
        .children
        .iter()
        .filter(|child| matches!(child, Node::Element(_)))
        .collect();
    assert_eq!(
        element_children.len(),
        1,
        "the run-in is reparented into the target"
    );
    let Node::Element(target) = &body.children[0] else {
        return Err(missing("target is not an element").into());
    };
    let Node::Element(run_in) = &target.children[0] else {
        return Err(missing("run-in is not the first target child").into());
    };
    assert_eq!(run_in.name, "div");
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("inline".to_owned())
    );
    assert_eq!(
        run_in
            .style
            .get("font-weight")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("bold".to_owned())
    );
    let mut runs = Vec::new();
    text_runs(target, &mut runs);
    assert_eq!(runs, ["Run-in header", "Start of block."]);
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// Intervening in-flow inline content prevents reparenting; under the legacy
/// WPT run-in model the unreparented run-in lays out as a block.
#[test]
fn run_in_does_not_cross_an_inline_sibling() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>Run-in header</div><span>Inline.</span><div>Start.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let names: Vec<_> = body
        .children
        .iter()
        .filter_map(|child| match child {
            Node::Element(element) => Some(element.name),
            Node::Text(_) => None,
        })
        .collect();
    assert_eq!(names, ["div", "span", "div"]);
    let Node::Element(run_in) = &body.children[0] else {
        return Err(missing("first child is not the run-in").into());
    };
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("block".to_owned())
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// The legacy WPT run-in model: an in-flow block descendant inhibits running
/// in, while an out-of-flow descendant does not.
#[test]
fn run_in_block_descendant_inhibits_reparenting() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>Run-in header<div></div></div><div>Start.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let Node::Element(run_in) = &body.children[0] else {
        return Err(missing("first child is not the run-in").into());
    };
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("block".to_owned())
    );
    assert_eq!(
        body.children.len(),
        2,
        "the run-in stays outside the target"
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// Reparenting recurses through leading block children until the run-in is in
/// the deepest following paragraph, as CSS Display 3 §5 requires.
#[test]
fn run_in_reparenting_recurses_into_nested_blocks() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>Head</div><div id=outer><div id=inner>Text.</div></div></body></html>",
        "div { display: block; } .run-in { display: run-in; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let Node::Element(outer) = &body.children[0] else {
        return Err(missing("outer is missing").into());
    };
    let Node::Element(inner) = &outer.children[0] else {
        return Err(missing("inner is missing").into());
    };
    let Node::Element(run_in) = &inner.children[0] else {
        return Err(missing("run-in did not recurse into the inner block").into());
    };
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("inline".to_owned())
    );
    let mut runs = Vec::new();
    text_runs(inner, &mut runs);
    assert_eq!(runs, ["Head", "Text."]);
    Ok(())
}

/// Preserved separator white space is inline content, so it inhibits running
/// in and the unreparented run-in becomes a legacy block box.
#[test]
fn run_in_does_not_cross_preserved_white_space() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div id=container><div class=run-in>Run-in header</div> <div>Start.</div></div></body></html>",
        "div { display: block; } .run-in { display: run-in; } #container { white-space: pre; } #container > * { white-space: normal; }",
    )?;
    let root = arena.root();
    let mut elements = Vec::new();
    view_elements(&root, &mut elements);
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let Node::Element(container) = &body.children[0] else {
        return Err(missing("container is missing").into());
    };
    let Node::Element(run_in) = &container.children[0] else {
        return Err(missing("run-in is missing").into());
    };
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("block".to_owned())
    );
    assert!(elements.starts_with(&["html", "body", "div", "div"]));
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// Intervening out-of-flow boxes do not inhibit running in. A trailing box
/// leaves the space in front of the target so it cannot shorten the line the
/// run-in starts; separator white space does not become a rendered space
/// before the target's own text.
#[test]
fn run_in_leaves_trailing_out_of_flow_without_separator_space() -> TestResult {
    let (_document, arena) = built(
        "<html><body>\n  <div class=run-in>Head</div>\n  <span class=float></span>\n  <div id=target>Text.</div>\n</body></html>",
        "div { display: block; } .run-in { display: run-in; } .float { float: right; width: 10px; height: 10px; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let target = body
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "div" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("target is missing"))?;
    let mut runs = Vec::new();
    text_runs(target, &mut runs);
    assert_eq!(runs, ["Head", "Text."]);
    let float_count = target
        .children
        .iter()
        .filter(|child| {
            matches!(child, Node::Element(element) if element.style.get("float").is_some_and(|value| value.serialize() == "right"))
        })
        .count();
    assert_eq!(
        float_count, 0,
        "the trailing float stayed outside the target"
    );
    assert!(
        body.children.iter().any(|child| {
            matches!(child, Node::Element(element) if element.style.get("float").is_some_and(|value| value.serialize() == "right"))
        }),
        "the trailing float remains in the source flow"
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// A float the sequence jumps over is carried past the block the run-in joined.
///
/// Spec: CSS 2.1 §9.5.1 (rule 6 of float positioning: a float's outer top may
/// not be higher than a line box an earlier element generated). Once the run-in
/// starts the target's first line, the skipped float no longer precedes that
/// line, so it must not shorten it.
#[test]
fn run_in_carries_a_jumped_float_past_the_target() -> TestResult {
    let (document, arena) = built(
        "<html><body><div class=run-in>Head</div><div class=float>F</div><div id=target>Text.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; } \
         .float { float: right; width: 40px; height: 8px; } \
         #target { border: 2px solid black; }",
    )?;
    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let target_slot = document
        .get_element_by_id("target")?
        .ok_or_else(|| missing("no target"))?;
    let target = all
        .iter()
        .find(|fragment| fragment.node == Some(target_slot))
        .ok_or_else(|| missing("target generated no box"))?;
    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or_else(|| missing("no line box"))?;
    let floated = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Float { .. }))
        .ok_or_else(|| missing("no float box"))?;
    assert!(
        near(line.rect.width, target.rect.width - 4.0),
        "the first line keeps the target's content width: line {} target {}",
        line.rect.width,
        target.rect.width
    );
    assert!(
        floated.rect.y >= target.rect.y + target.rect.height - 0.01,
        "the float follows the target block: float {} target bottom {}",
        floated.rect.y,
        target.rect.y + target.rect.height
    );
    Ok(())
}

/// A reparented replaced run-in is formatted as if originally parented there.
///
/// Spec: CSS Display 3 §5 ("The reparented content is then formatted as if
/// originally parented there", CSS 2.1 §10.2 percentage widths). The image's
/// percentages therefore resolve against the target's content box, not the
/// zero-size container it was written in.
#[test]
fn replaced_run_in_resolves_percentages_against_the_target() -> TestResult {
    let (document, arena) = built(
        "<html><body><div id=container><img class=run-in src=gone.png><div id=target>Text.</div></div></body></html>",
        "div { display: block; } .run-in { display: run-in; width: 20%; height: 50%; } \
         #container { width: 0; height: 0; } \
         #target { width: 500px; height: 200px; }",
    )?;
    let result = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let target_slot = document
        .get_element_by_id("target")?
        .ok_or_else(|| missing("no target"))?;
    let target = all
        .iter()
        .find(|fragment| fragment.node == Some(target_slot))
        .ok_or_else(|| missing("target generated no box"))?;
    let image = all
        .iter()
        .find(|fragment| {
            fragment.node.is_some_and(|slot| {
                document
                    .element_local_name(slot)
                    .is_ok_and(|name| name == "img")
            })
        })
        .ok_or_else(|| missing("the run-in image generated no box"))?;
    assert_eq!(
        image.rect.width, 100.0,
        "20% of the target's 500px content box"
    );
    assert_eq!(
        image.rect.height, 100.0,
        "50% of the target's 200px content box"
    );
    assert!(
        image.rect.y >= target.rect.y && image.rect.x >= target.rect.x,
        "the image sits inside the target: image {:?} target {:?}",
        image.rect,
        target.rect
    );
    Ok(())
}

/// An earlier run-in cannot pass through a following run-in. The following
/// run-in is then considered independently and can join the block itself.
#[test]
fn run_in_does_not_cross_another_run_in() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>First</div><div class=run-in>Second</div><div>Target.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let boxes: Vec<_> = body
        .children
        .iter()
        .filter_map(|child| match child {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
        .collect();
    assert_eq!(boxes.len(), 2, "only the first run-in remains a sibling");
    assert_eq!(
        boxes[0]
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("block".to_owned())
    );
    let Node::Element(second) = &boxes[1].children[0] else {
        return Err(missing("second run-in did not join the target").into());
    };
    assert_eq!(
        second
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("inline".to_owned())
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// Legacy run-in clearance is transferred to the block the run-in joins.
#[test]
fn run_in_clearance_moves_to_its_target() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=float>Float</div><div class=run-in>Some</div><div>text.</div></body></html>",
        "div { display: block; } .float { float: left; } .run-in { display: run-in; clear: both; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let target = body
        .children
        .iter()
        .filter_map(|child| match child {
            Node::Element(element) if element.name == "div" => Some(element),
            _ => None,
        })
        .nth(1)
        .ok_or_else(|| missing("target is missing"))?;
    assert_eq!(
        target
            .style
            .get("clear")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("both".to_owned())
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// Table repair inside a flow run-in uses inline-table wrappers, so a
/// table-internal child does not become a block that inhibits running in.
#[test]
fn run_in_table_cell_child_does_not_inhibit_reparenting() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=run-in>Run-in <span><span>header</span></span></div><div>Target.</div></body></html>",
        "div { display: block; } .run-in { display: run-in; } .run-in > span > span { display: table-cell; }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let Node::Element(target) = &body.children[0] else {
        return Err(missing("target is missing").into());
    };
    let Node::Element(run_in) = &target.children[0] else {
        return Err(missing("run-in did not join the target").into());
    };
    assert_eq!(
        run_in
            .style
            .get("display")
            .map(ae_style::computed::PropertyValue::serialize),
        Some("inline".to_owned())
    );
    arena.layout(&ConstraintSpace::horizontal(400.0))?;
    Ok(())
}

/// A string `::before` is a child box. Nesting `&` inside the pseudo does not
/// repaint it, because `&` cannot represent a pseudo-element.
#[test]
fn before_string_is_a_child_and_ignores_pseudo_parent_nesting() -> TestResult {
    let (_document, arena) = built(
        "<div class=box></div>",
        ".box::before { content: \"\"; background-color: green; }
         .box::before { & { background-color: red; } }",
    )?;
    let root = arena.root();
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "body" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no body"))?;
    let div = body
        .children
        .iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "div" => Some(element),
            _ => None,
        })
        .ok_or_else(|| missing("no div"))?;
    assert_eq!(
        div.children.len(),
        1,
        "the empty string still generates ::before"
    );
    let Node::Element(before) = &div.children[0] else {
        return Err(missing("::before is not an element").into());
    };
    assert_eq!(before.name, "before");
    let background = before
        .style
        .get("background-color")
        .ok_or_else(|| missing("no background"))?;
    assert_eq!(background.serialize(), "rgb(0, 128, 0)");

    let (_document, arena) = built(
        "<div class=box></div>",
        ".box { display: grid; width: 30px; height: 30px; background-color: red; }
         .box::before { content: \"\"; background-color: green; }
         .box::before { & { background-color: red; } }",
    )?;
    let result = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let summary: Vec<String> = all
        .iter()
        .map(|fragment| {
            format!(
                "{:?} {:.1}x{:.1} kids={}",
                fragment.kind,
                fragment.rect.width,
                fragment.rect.height,
                fragment.children.len()
            )
        })
        .collect();
    let filled = all
        .iter()
        .filter(|fragment| near(fragment.rect.width, 30.0) && near(fragment.rect.height, 30.0))
        .count();
    assert!(
        filled >= 2,
        "the grid and its ::before should both be 30x30: {summary:?}"
    );
    Ok(())
}

/// CSS Grid §6. Whitespace beside a stretched item must not create implicit tracks.
#[test]
fn grid_ignores_white_space_items_when_resolving_percentage_heights() -> TestResult {
    let (_, arena) = built(
        "<main> \n<section><span><b></b></span></section><i>\t </i> </main>",
        "main {display:grid;width:40px;height:36px}
         i {display:contents}
         b {display:inline-block;width:100%;height:100%}",
    )?;
    assert_eq!(arena.text_count(), 0);
    assert_eq!(arena.node_slots().len(), 6);
    let result = arena.layout(&ConstraintSpace::horizontal(200.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let item = all
        .iter()
        .find(|f| matches!(f.kind, FragmentKind::InlineBlock))
        .ok_or_else(|| missing("missing stretched inline-block"))?;
    assert!(near(item.rect.width, 40.0));
    assert!(near(item.rect.height, 36.0));
    Ok(())
}

/// CSS Flexbox §4. Keep visible runs, including nonbreaking spaces, as one item.
#[test]
fn flex_text_preserves_nonbreaking_spaces_and_anonymous_item_slots() -> TestResult {
    let (_, arena) = built(
        "<main> \t<div></div> \u{00a0}<span>B</span> </main>",
        "main {display:flex} span {display:contents}",
    )?;
    let root = arena.root();
    let mut runs = Vec::new();
    text_runs(&root, &mut runs);
    assert_eq!(runs, [" \u{00a0}", "B", " "]);
    let mut elements = Vec::new();
    view_elements(&root, &mut elements);
    assert_eq!(elements, ["html", "body", "main", "div", "", ""]);
    assert_eq!(arena.node_slots().len(), elements.len() + runs.len());
    assert_eq!(arena.node_slot(4), arena.node_slot(2));
    Ok(())
}

/// Block flow: two `div`s with fixed heights are stacked and sized by the body's width.
#[test]
fn block_flow_sizes_and_stacks_blocks() -> TestResult {
    let (_document, arena) = arena(
        "<html><body><div id=a style=\"height: 20px\"></div>\
         <div id=b style=\"height: 30px\"></div></body></html>",
    )?;
    // html, body, and the two divs. `<head>` generates no box (`display: none`).
    assert_eq!(arena.element_count(), 4, "rendered elements");
    assert_eq!(arena.text_count(), 0, "no text runs");
    assert_eq!(arena.fonts().len(), 1, "one shared face set");

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let root = &result.fragment_tree.root;
    assert!(
        near(root.rect.width, 400.0),
        "root width {}",
        root.rect.width
    );

    let body = root.children.first().ok_or_else(|| missing("no body"))?;
    assert!(
        near(body.rect.width, 384.0),
        "body width {}",
        body.rect.width
    );
    assert!(
        near(body.rect.height, 50.0),
        "body height {}",
        body.rect.height
    );

    let mut all = Vec::new();
    fragments(root, &mut all);
    let twenty = all
        .iter()
        .find(|fragment| near(fragment.rect.height, 20.0))
        .ok_or_else(|| missing("no 20px block"))?;
    let thirty = all
        .iter()
        .find(|fragment| near(fragment.rect.height, 30.0))
        .ok_or_else(|| missing("no 30px block"))?;
    assert!(matches!(twenty.kind, FragmentKind::Block));
    assert!(matches!(thirty.kind, FragmentKind::Block));
    assert!(near(twenty.rect.width, 384.0), "first block width");
    assert!(near(thirty.rect.width, 384.0), "second block width");
    assert!(
        near(thirty.rect.y - twenty.rect.y, 20.0),
        "blocks stack: {} then {}",
        twenty.rect.y,
        thirty.rect.y
    );
    Ok(())
}

/// Inline text: one text run shapes into glyphs on a line box.
#[test]
fn inline_text_shapes_on_a_line() -> TestResult {
    let (_document, arena) = arena("<html><body><p>Hello world</p></body></html>")?;
    assert_eq!(arena.text_count(), 1, "one coalesced text run");

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);

    let line = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .ok_or_else(|| missing("no line box"))?;
    assert!(line.rect.height > 0.0, "line height {}", line.rect.height);

    let text: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    assert!(!text.is_empty(), "no text fragment");
    let glyphs: usize = text.iter().map(|fragment| fragment.glyphs.len()).sum();
    assert!(glyphs >= 10, "glyphs for \"Hello world\": {glyphs}");
    assert!(
        text.iter().any(|fragment| fragment.rect.width > 0.0),
        "text run has no inline size"
    );
    Ok(())
}

/// Pre-order DOM slots of the nested fixture below, derived by walking the real tree.
///
/// Order: `html`, `body`, `div#outer`, its leading text, `p#para`, its leading text,
/// `em#em`, the `em` text, `div#tail`, and `outer`'s trailing text.
fn nested_fixture_slots(document: &Document) -> Result<[NodeSlot; 10], Box<dyn Error>> {
    let outer = document
        .get_element_by_id("outer")?
        .ok_or_else(|| missing("no outer"))?;
    let body = document.parent(outer)?.ok_or_else(|| missing("no body"))?;
    let html = document.parent(body)?.ok_or_else(|| missing("no html"))?;
    assert_eq!(document.parent(html)?, Some(document.root()));
    let para = document
        .get_element_by_id("para")?
        .ok_or_else(|| missing("no para"))?;
    assert_eq!(
        document.parent(para)?,
        Some(outer),
        "para is an outer child"
    );
    let before = document
        .first_child(outer)?
        .ok_or_else(|| missing("no before"))?;
    assert_eq!(document.node_type(before)?, 3, "outer starts with text");
    let text = document
        .first_child(para)?
        .ok_or_else(|| missing("no text"))?;
    assert_eq!(document.node_type(text)?, 3, "para starts with text");
    let em = document
        .next_sibling(text)?
        .ok_or_else(|| missing("no em"))?;
    let em_text = document
        .first_child(em)?
        .ok_or_else(|| missing("no em text"))?;
    let tail = document
        .get_element_by_id("tail")?
        .ok_or_else(|| missing("no tail"))?;
    assert_eq!(
        document.next_sibling(para)?,
        Some(tail),
        "tail follows para"
    );
    let after = document
        .next_sibling(tail)?
        .ok_or_else(|| missing("no after"))?;
    assert_eq!(document.node_type(after)?, 3, "outer ends with text");
    Ok([
        html, body, outer, before, para, text, em, em_text, tail, after,
    ])
}

/// Nested block/inline content keeps its source order and its originating DOM slots.
#[test]
fn nested_tree_preserves_preorder_slots() -> TestResult {
    let (document, arena) = arena(
        "<html><body><div id=outer>before <p id=para>text <em id=em>em</em></p>\
         <div id=tail></div>after </div></body></html>",
    )?;
    assert_eq!(
        arena.element_count(),
        6,
        "html, body, outer, para, em, tail"
    );
    assert_eq!(
        arena.text_count(),
        4,
        "two runs in outer, one each in p and em"
    );

    let expected = nested_fixture_slots(&document)?;
    assert_eq!(arena.node_slots(), expected, "pre-order DOM slots");
    for (index, slot) in expected.iter().enumerate() {
        assert_eq!(arena.node_slot(index), Some(*slot), "slot at {index}");
    }
    assert_eq!(arena.node_slot(expected.len()), None, "past the end");

    let view = arena.root();
    let mut runs = Vec::new();
    text_runs(&view, &mut runs);
    assert_eq!(
        runs,
        ["before ", "text ", "em", "after "],
        "text runs in tree order"
    );

    // The view's element pre-order names must be the DOM names of the slots recorded for
    // those same pre-order positions: that pair is what a fragment-to-DOM mapping needs.
    let mut names = Vec::new();
    view_elements(&view, &mut names);
    let mut dom_names = Vec::new();
    for slot in expected {
        if document.node_type(slot)? == 1 {
            dom_names.push(document.element_local_name(slot)?);
        }
    }
    assert_eq!(names, dom_names, "view pre-order matches source elements");

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    assert!(
        all.iter()
            .any(|fragment| matches!(fragment.kind, FragmentKind::AnonymousBlock)),
        "layout wraps the inline run in an anonymous block"
    );
    assert!(
        all.iter()
            .any(|fragment| matches!(fragment.kind, FragmentKind::Text)
                && !fragment.glyphs.is_empty()),
        "nested inline text shaped"
    );
    assert!(
        all.iter()
            .any(|fragment| matches!(fragment.kind, FragmentKind::Block)
                && near(fragment.rect.width, 384.0)
                && fragment.rect.height == 0.0),
        "empty tail block is laid out"
    );
    Ok(())
}

/// Adjacent DOM text nodes become one text run keyed by the first text node.
#[test]
fn adjacent_text_nodes_coalesce() -> TestResult {
    let mut document = Document::new()?;
    document.set_document_html("<html><body><p id=p>Hello </p></body></html>")?;
    let p = document
        .get_element_by_id("p")?
        .ok_or_else(|| missing("no paragraph"))?;
    let first = document.first_child(p)?.ok_or_else(|| missing("no text"))?;
    let second = document.create_text("world")?;
    document.append_child(p, second)?;
    assert_eq!(document.next_sibling(first)?, Some(second), "adjacent text");

    let styles = RenderTree::build(&document);
    let arena = LayoutArena::build(&document, &styles, fonts()?)?;
    assert_eq!(arena.text_count(), 1, "one run for two DOM text nodes");
    let body = document.parent(p)?.ok_or_else(|| missing("no body"))?;
    let html = document.parent(body)?.ok_or_else(|| missing("no html"))?;
    assert_eq!(
        arena.node_slots(),
        [html, body, p, first],
        "the run keeps the first text node's slot"
    );

    let view = arena.root();
    let mut runs = Vec::new();
    text_runs(&view, &mut runs);
    assert_eq!(runs, ["Hello world"], "coalesced character data");

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let glyphs: usize = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .map(|fragment| fragment.glyphs.len())
        .sum();
    assert!(glyphs >= 10, "coalesced text shaped: {glyphs} glyphs");
    Ok(())
}

/// Used border box of the element with `id`.
struct LaidBox {
    kind: FragmentKind,
    width: f64,
    height: f64,
    children: usize,
}

fn element_box(markup: &str, id: &str) -> Result<LaidBox, Box<dyn Error>> {
    let (document, arena) = arena(markup)?;
    let slot = document.get_element_by_id(id)?.ok_or_else(|| missing(id))?;
    let result = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let fragment = all
        .into_iter()
        .find(|fragment| fragment.node == Some(slot))
        .ok_or_else(|| missing("no box"))?;
    Ok(LaidBox {
        kind: fragment.kind.clone(),
        width: fragment.rect.width,
        height: fragment.rect.height,
        children: fragment.children.len(),
    })
}

/// An HTML `canvas` is an atomic replaced box at its bitmap size.
///
/// The default bitmap is 300×150. A non-negative integer attribute sets that
/// axis. An invalid attribute keeps the default. A definite CSS size wins.
/// `display: inline` is atomic; `display: block` stays a block. Children of
/// the box are the fallback content and are not generated.
#[test]
fn canvas_lays_out_at_its_bitmap_size() -> TestResult {
    let cases = [
        (
            "<html><body><canvas id=c></canvas></body></html>",
            300.0,
            150.0,
        ),
        (
            "<html><body><canvas id=c width=40 height=10></canvas></body></html>",
            40.0,
            10.0,
        ),
        (
            "<html><body><canvas id=c width=\" 40 \"></canvas></body></html>",
            40.0,
            150.0,
        ),
        (
            "<html><body><canvas id=c width=40.5 height=20></canvas></body></html>",
            300.0,
            20.0,
        ),
        (
            "<html><body><canvas id=c width=nope height=10px></canvas></body></html>",
            300.0,
            150.0,
        ),
        (
            "<html><body><canvas id=c width=0 height=0></canvas></body></html>",
            0.0,
            0.0,
        ),
        (
            "<html><body><canvas id=c style=\"width: 192px; height: 64px\"></canvas></body></html>",
            192.0,
            64.0,
        ),
        (
            "<html><body><canvas id=c width=40 style=\"width: 80px\"></canvas></body></html>",
            80.0,
            300.0,
        ),
        (
            "<html><body><canvas id=c style=\"position: relative; width: 192px; height: 192px; opacity: 0.2\"></canvas></body></html>",
            192.0,
            192.0,
        ),
    ];
    for (markup, width, height) in cases {
        let laid = element_box(markup, "c")?;
        assert!(
            matches!(laid.kind, FragmentKind::InlineBlock),
            "{markup} kind {:?}",
            laid.kind
        );
        assert!(near(laid.width, width), "{markup} width {}", laid.width);
        assert!(near(laid.height, height), "{markup} height {}", laid.height);
        assert_eq!(laid.children, 0, "{markup}");
    }

    let block = element_box(
        "<html><body><canvas id=c style=\"display: block; width: 20px; height: 10px\"></canvas></body></html>",
        "c",
    )?;
    assert!(
        matches!(block.kind, FragmentKind::Block),
        "{:?}",
        block.kind
    );
    assert!(near(block.width, 20.0), "block width {}", block.width);
    assert!(near(block.height, 10.0), "block height {}", block.height);
    Ok(())
}

/// Fallback content of a supported canvas is not in the box tree.
#[test]
fn canvas_fallback_content_generates_no_box() -> TestResult {
    let (document, projected) = arena(
        "<html><body><canvas id=c width=20 height=10><p id=fallback>hidden</p></canvas></body></html>",
    )?;
    assert_eq!(projected.element_count(), 3, "html, body, and canvas");
    assert_eq!(projected.text_count(), 0, "fallback text is not copied");
    let canvas = document
        .get_element_by_id("c")?
        .ok_or_else(|| missing("canvas"))?;
    let fallback = document
        .get_element_by_id("fallback")?
        .ok_or_else(|| missing("fallback"))?;
    assert_eq!(
        document.parent(fallback)?,
        Some(canvas),
        "the child stays in the DOM"
    );
    assert!(projected.node_slots().contains(&canvas));
    assert!(!projected.node_slots().contains(&fallback));

    let result = projected.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let laid = all
        .iter()
        .find(|fragment| fragment.node == Some(canvas))
        .ok_or_else(|| missing("canvas box"))?;
    assert!(near(laid.rect.width, 20.0), "width {}", laid.rect.width);
    assert!(near(laid.rect.height, 10.0), "height {}", laid.rect.height);
    assert!(laid.children.is_empty(), "no fallback boxes");

    let (_document, hidden) =
        arena("<html><body><canvas style=\"display: none\"><p>x</p></canvas></body></html>")?;
    assert_eq!(
        hidden.element_count(),
        2,
        "a hidden canvas generates no box"
    );
    assert_eq!(hidden.text_count(), 0);
    assert!(hidden.hidden_element_count() >= 1);
    Ok(())
}

/// HTML `<audio>` follows WHATWG HTML §4.8.10.14 & §15.3.2: without `controls`
/// it generates no box; with `controls` it projects as an atomic replaced box.
#[test]
fn audio_projects_hidden_without_controls_and_atomic_with_controls() -> TestResult {
    let (_doc, hidden) = arena("<html><body><audio></audio></body></html>")?;
    assert_eq!(
        hidden.element_count(),
        2,
        "audio without controls generates no box"
    );
    assert!(hidden.hidden_element_count() >= 1);

    let (_doc, visible) = arena("<html><body><audio controls></audio></body></html>")?;
    let result = visible.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut flat = Vec::new();
    fragments(&result.fragment_tree.root, &mut flat);
    assert!(
        flat.iter()
            .any(|f| near(f.rect.width, 300.0) && near(f.rect.height, 32.0)),
        "expected 300x32 atomic box for <audio controls>"
    );
    Ok(())
}

/// Spec: SVG 2 §8.12 & CSS Sizing 4 §5.1 — a replaced `<svg>` with a `viewBox`
/// preserves its intrinsic aspect ratio when CSS leaves `aspect-ratio` auto.
#[test]
fn replaced_svg_viewbox_sets_aspect_ratio_when_css_auto() -> TestResult {
    fn find_svg<'a>(el: &'a ae_layout::ElementNode<'a>) -> Option<&'a ae_layout::ElementNode<'a>> {
        if el.name == "svg" {
            return Some(el);
        }
        for child in &el.children {
            if let ae_layout::Node::Element(sub) = child
                && let Some(found) = find_svg(sub)
            {
                return Some(found);
            }
        }
        None
    }
    let (_doc, built) = arena(
        "<html><body><div style=\"width: 200px\"><svg width=\"100%\" height=\"100%\" viewBox=\"0 0 200 100\"></svg></div></body></html>",
    )?;
    let root = built.root();
    let svg = find_svg(&root).ok_or_else(|| missing("svg element"))?;
    match svg.style.get("aspect-ratio") {
        Some(ae_style::PropertyValue::Number(r)) => assert!(near(*r, 2.0), "got ratio {r}"),
        other => return Err(format!("expected aspect-ratio Number(2.0), got {other:?}").into()),
    }
    Ok(())
}

/// Spec: CSS 2.2 §10.3.2 & CSS Sizing 4 §5.1 — a replaced box with a non-`px`
/// length (`rem`/`em`/`%`) on one axis and `auto` on the other preserves its
/// intrinsic aspect ratio instead of snapping the `auto` axis to unscaled px.
#[test]
fn atomic_replaced_transfers_aspect_ratio_for_non_px_single_axis() -> TestResult {
    let (_doc, built) = arena(
        "<html><body style=\"font-size: 16px\"><canvas width=\"400\" height=\"200\" style=\"height: 2rem; width: auto\"></canvas></body></html>",
    )?;
    let laid = built.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut flat = Vec::new();
    fragments(&laid.fragment_tree.root, &mut flat);
    assert!(
        flat.iter()
            .any(|f| near(f.rect.height, 32.0) && near(f.rect.width, 64.0)),
        "expected 64x32 box (2:1 ratio at 2rem=32px), got {:?}",
        flat.iter()
            .map(|f| (f.rect.width, f.rect.height))
            .collect::<Vec<_>>()
    );
    Ok(())
}

/// Widget inputs generate an atomic box at the UA size instead of refusing.
///
/// Spec: WHATWG HTML §4.10.5, §15.5.1 (checkbox and radio UA size).
#[test]
fn widget_inputs_project_atomic_boxes() -> TestResult {
    for (markup, width, height) in [
        (
            "<html><body><input type=checkbox></body></html>",
            13.0,
            13.0,
        ),
        ("<html><body><input type=radio></body></html>", 13.0, 13.0),
        ("<html><body><input type=color></body></html>", 44.0, 23.0),
        ("<html><body><input type=range></body></html>", 129.0, 21.0),
        ("<html><body><input type=submit></body></html>", 0.0, 0.0),
        ("<html><body><input type=date></body></html>", 0.0, 0.0),
    ] {
        let (document, arena) = arena(markup)?;
        let laid = arena.layout(&ConstraintSpace::horizontal(600.0))?;
        let mut all = Vec::new();
        fragments(&laid.fragment_tree.root, &mut all);
        let input = all
            .iter()
            .find(|fragment| {
                fragment.node.is_some_and(|slot| {
                    document
                        .element_local_name(slot)
                        .is_ok_and(|name| name == "input")
                })
            })
            .ok_or_else(|| missing("no input fragment"))?;
        assert!(
            matches!(input.kind, FragmentKind::InlineBlock),
            "{markup}: widget is atomic"
        );
        if width > 0.0 {
            assert!(
                near(input.rect.width, width),
                "{markup}: width {}",
                input.rect.width
            );
            assert!(
                near(input.rect.height, height),
                "{markup}: height {}",
                input.rect.height
            );
        }
        assert!(
            input.rect.width > 0.0 && input.rect.height > 0.0,
            "{markup}: positive box"
        );
    }
    Ok(())
}

/// A frame without a bitmap still occupies its UA replaced box.
///
/// Spec: CSS 2.2 §10.3.2 (300x150 default), WHATWG HTML §4.8.5 (dimension
/// attributes), §15.5.1.1 (the UA draws the frame's box).
#[test]
fn unloaded_frames_project_their_ua_box() -> TestResult {
    // The UA frame border is 2px on each side and content-box sizing applies,
    // so the border box is the attribute size plus 4 px (or 304x154 default).
    for (markup, width, height) in [
        (
            "<html><body><iframe width=200 height=100></iframe></body></html>",
            204.0,
            104.0,
        ),
        ("<html><body><iframe></iframe></body></html>", 304.0, 154.0),
        ("<html><body><embed></body></html>", 300.0, 150.0),
        ("<html><body><object></object></body></html>", 300.0, 150.0),
    ] {
        let (document, laid_arena) = arena(markup)?;
        let laid = laid_arena.layout(&ConstraintSpace::horizontal(800.0))?;
        let mut all = Vec::new();
        fragments(&laid.fragment_tree.root, &mut all);
        let frame = all
            .iter()
            .find(|fragment| {
                fragment.node.is_some_and(|slot| {
                    document
                        .element_local_name(slot)
                        .is_ok_and(|name| matches!(name, "iframe" | "embed" | "object"))
                })
            })
            .ok_or_else(|| missing("no frame fragment"))?;
        assert!(
            matches!(frame.kind, FragmentKind::InlineBlock),
            "{markup}: a frame is an atomic replaced box"
        );
        assert!(
            near(frame.rect.width, width),
            "{markup}: width {}",
            frame.rect.width
        );
        assert!(
            near(frame.rect.height, height),
            "{markup}: height {}",
            frame.rect.height
        );
    }
    Ok(())
}

/// An `<img>` whose bytes are absent renders its alternative presentation.
///
/// Spec: WHATWG HTML §4.8.4.3.4 (broken image state), §4.8.4.4 (`alt`), and
/// §15.5.1.1 (UA alternative presentation). Before this change a missing or
/// undecodable image aborted the whole page with
/// `unsupported layout input element: img`.
#[test]
fn unloaded_images_project_alternative_presentation() -> TestResult {
    // Explicit dimensions win over the placeholder size.
    let (document, laid_arena) =
        arena("<html><body><img src=gone.png width=40 height=24></body></html>")?;
    let laid = laid_arena.layout(&ConstraintSpace::horizontal(600.0))?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);
    let image = all
        .iter()
        .find(|fragment| {
            fragment.node.is_some_and(|slot| {
                document
                    .element_local_name(slot)
                    .is_ok_and(|name| name == "img")
            })
        })
        .ok_or_else(|| missing("no img fragment"))?;
    assert!(matches!(image.kind, FragmentKind::InlineBlock));
    assert!(near(image.rect.width, 40.0), "width {}", image.rect.width);
    assert!(
        near(image.rect.height, 24.0),
        "height {}",
        image.rect.height
    );

    // Alt text becomes a text run inside the image box.
    let (document, laid_arena) =
        arena("<html><body><img src=gone.png alt=\"Logo\"></body></html>")?;
    let laid = laid_arena.layout(&ConstraintSpace::horizontal(600.0))?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);
    let image = all
        .iter()
        .find(|fragment| {
            fragment.node.is_some_and(|slot| {
                document
                    .element_local_name(slot)
                    .is_ok_and(|name| name == "img")
            })
        })
        .ok_or_else(|| missing("no img fragment"))?;
    let mut inside = Vec::new();
    fragments(image, &mut inside);
    let texts = inside
        .iter()
        .filter(|child| matches!(child.kind, FragmentKind::Text))
        .count();
    assert_eq!(texts, 1, "alt text paints inside the replaced box");

    // No source and no alt stays the zero-size spacer.
    let (document, laid_arena) = arena("<html><body><img></body></html>")?;
    let laid = laid_arena.layout(&ConstraintSpace::horizontal(600.0))?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);
    let image = all
        .iter()
        .find(|fragment| {
            fragment.node.is_some_and(|slot| {
                document
                    .element_local_name(slot)
                    .is_ok_and(|name| name == "img")
            })
        })
        .ok_or_else(|| missing("no img fragment"))?;
    assert!(near(image.rect.width, 0.0));
    Ok(())
}

/// Still-unsupported HTML-namespace replaced elements stay a typed gap.
#[test]
fn unsupported_boxes_are_reported() -> TestResult {
    let mut document = Document::new()?;
    document.set_document_html("<html><body></body></html>")?;
    let body = document
        .first_child(
            document
                .first_child(document.root())?
                .ok_or_else(|| missing("no html"))?,
        )?
        .ok_or_else(|| missing("no head"))?;
    let body = document
        .next_sibling(body)?
        .ok_or_else(|| missing("no body"))?;
    let html_svg = document.create_element("svg")?;
    document.append_child(body, html_svg)?;
    let styles = RenderTree::build(&document);
    let fonts = fonts()?;
    match LayoutArena::build(&document, &styles, fonts) {
        Err(LayoutTreeError::Unsupported { property, value }) => {
            assert_eq!(property, "element");
            assert_eq!(value, "svg");
        }
        other => {
            return Err(missing(&format!("expected Unsupported for html svg: {other:?}")).into());
        }
    }
    Ok(())
}

/// Spec: WHATWG HTML §4.5.28 & §15.3.2 (`wbr` is a soft line-break opportunity).
#[test]
fn wbr_projects_as_soft_wrap_opportunity() -> TestResult {
    let (_document, arena) = arena(
        "<html><body style=\"margin:0;font-size:16px\">\
         <p style=\"margin:0\">superlong<wbr>wordbreak</p>\
         </body></html>",
    )?;
    let wide = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let narrow = arena.layout(&ConstraintSpace::horizontal(60.0))?;
    assert!(
        narrow.fragment_tree.root.rect.height > wide.fragment_tree.root.rect.height,
        "expected <wbr> to wrap at narrow width: wide={}, narrow={}",
        wide.fragment_tree.root.rect.height,
        narrow.fragment_tree.root.rect.height
    );
    Ok(())
}

/// `content` on an element replaces its contents with generated boxes.
///
/// Spec: CSS Generated Content 3 §2. `content: ""` lays out the element's empty
/// box, and `content: "2"` lays out one text run whose glyph bounds match the
/// same character written in the document. Neither value refuses the document.
#[test]
fn element_content_strings_lay_out_text() -> TestResult {
    let (document, arena) = built(
        "<html><body><div id=empty>replaced</div>\
         <div id=two>replaced</div><div id=literal>2</div></body></html>",
        "#empty { content: \"\"; height: 10px; } #two { content: \"2\"; }",
    )?;
    let laid = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let slot = |id: &str| -> Result<NodeSlot, Box<dyn Error>> {
        document
            .get_element_by_id(id)?
            .ok_or_else(|| missing(id).into())
    };
    let empty = slot("empty")?;
    let two = slot("two")?;
    let literal = slot("literal")?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);

    let empty_box = all
        .iter()
        .find(|fragment| fragment.node == Some(empty))
        .ok_or_else(|| missing("no empty element box"))?;
    assert!(
        empty_box.children.is_empty(),
        "the replaced DOM child generates no box"
    );
    assert!(
        near(empty_box.rect.height, 10.0),
        "height {} for an empty generated box",
        empty_box.rect.height
    );

    let run = all
        .iter()
        .find(|fragment| matches!(fragment.kind, FragmentKind::Text) && fragment.node == Some(two))
        .ok_or_else(|| missing("no generated text run"))?;
    let reference = all
        .iter()
        .find(|fragment| {
            matches!(fragment.kind, FragmentKind::Text) && fragment.node == Some(literal)
        })
        .ok_or_else(|| missing("no literal text run"))?;
    assert_eq!(run.glyphs.len(), 1, "content: \"2\" is one glyph");
    assert_eq!(
        run.glyphs[0].glyph_id, reference.glyphs[0].glyph_id,
        "the generated run shapes the same character"
    );
    assert!(
        near(run.glyphs[0].advance, reference.glyphs[0].advance),
        "advance {} != {}",
        run.glyphs[0].advance,
        reference.glyphs[0].advance
    );
    assert!(
        near(run.rect.width, reference.rect.width) && run.rect.width > 0.0,
        "generated run width {} != {}",
        run.rect.width,
        reference.rect.width
    );
    Ok(())
}

/// An absolutely positioned box under a `display: contents` ancestor is placed
/// against the nearest ancestor that generates a box.
///
/// Spec: CSS Position 3 §2 and §3.1 (nearest containing block), CSS Display 3
/// §2.5 (a contents element generates no box). `right: 0` resolves against the
/// host's padding box, which a boxless ancestor cannot provide.
#[test]
fn absolute_under_contents_ancestor_uses_the_next_box() -> TestResult {
    let (document, arena) = built(
        "<html><body><div id=host><div id=contents><div id=abs></div></div></div></body></html>",
        "#host { position: relative; padding: 10px; height: 50px; } \
         #contents { display: contents; position: relative; padding-left: 30px; } \
         #abs { position: absolute; top: 7px; right: 0; width: 20px; height: 10px; }",
    )?;
    let laid = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let host_slot = document
        .get_element_by_id("host")?
        .ok_or_else(|| missing("host"))?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);
    let host = all
        .iter()
        .find(|fragment| fragment.node == Some(host_slot))
        .ok_or_else(|| missing("no host box"))?;
    let abs = all
        .iter()
        .find(|fragment| near(fragment.rect.width, 20.0) && near(fragment.rect.height, 10.0))
        .ok_or_else(|| missing("no absolute box"))?;
    assert!(
        near(abs.rect.y, host.rect.y + 7.0),
        "top resolves against the host padding edge: {}",
        abs.rect.y
    );
    assert!(
        near(abs.rect.x, host.rect.x + host.rect.width - 20.0),
        "right resolves against the host padding box, not the boxless ancestor: {}",
        abs.rect.x
    );
    assert_eq!(laid.dropped_out_of_flow, 0);
    Ok(())
}

/// A `br` ends the line it sits on. The next text starts on the following line.
#[test]
fn br_forces_the_following_text_onto_the_next_line() -> TestResult {
    let (_document, arena) = arena("<html><body><p>a<br>b</p></body></html>")?;
    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let lines: Vec<_> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
        .collect();
    assert_eq!(lines.len(), 2, "the break splits the paragraph");
    assert!(
        lines[1].rect.y >= lines[0].rect.y + lines[0].rect.height - 0.01,
        "the second line starts at or below the first"
    );
    assert!(
        lines[0]
            .children
            .iter()
            .any(|child| matches!(child.kind, FragmentKind::Text) && child.glyphs.len() == 1),
        "the first line carries 'a'"
    );
    assert!(
        lines[1]
            .children
            .iter()
            .any(|child| matches!(child.kind, FragmentKind::Text) && child.glyphs.len() == 1),
        "the second line carries 'b'"
    );
    Ok(())
}

/// `display: none` subtrees generate no boxes and their text is never copied.
#[test]
fn hidden_subtrees_are_pruned() -> TestResult {
    let (_document, arena) = arena(
        "<html><body><div id=hide style=\"display: none\"><p>hidden</p></div>\
         <div id=show style=\"height: 5px\"></div></body></html>",
    )?;
    assert_eq!(arena.element_count(), 3, "html, body, and the visible div");
    assert_eq!(arena.text_count(), 0, "hidden text is not copied");
    assert_eq!(arena.node_slots().len(), 3);
    assert!(arena.hidden_element_count() > 0, "pruning is counted");

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    assert!(
        all.iter().any(|fragment| near(fragment.rect.height, 5.0)),
        "visible block is laid out"
    );
    Ok(())
}

/// Every element box names the DOM element the arena recorded for it, in pre-order.
///
/// This is the render identity bridge: the arena owns the pre-order slot list, layout
/// copies each slot onto the box the element generates, and a paint pass can then map a
/// fragment to the computed style of its governing element without guessing an index.
#[test]
fn fragment_identity_matches_arena_preorder() -> TestResult {
    let (document, arena) = arena(
        "<html><body><div id=a><p id=b>alpha</p><div id=c><div id=d>gamma</div></div></div>\
         <div id=table style=\"display: table\">\
         <div id=row style=\"display: table-row\">\
         <div id=cell style=\"display: table-cell\">delta</div></div></div>\
         </body></html>",
    )?;
    assert_eq!(
        arena.element_count(),
        9,
        "html, body, a, b, c, d, table, row, cell"
    );
    assert_eq!(arena.text_count(), 3, "alpha, gamma, delta");

    // The arena's slot list is the pre-order in which the view materializes. Element
    // slots are its slot entries whose DOM node is an element; text runs interleave.
    let mut element_slots = Vec::new();
    for slot in arena.node_slots() {
        assert!(
            document.node_type(*slot)? == 1 || document.node_type(*slot)? == 3,
            "{slot:?} is an element or a text run"
        );
        if document.node_type(*slot)? == 1 {
            element_slots.push(*slot);
        }
    }
    assert_eq!(
        element_slots.len(),
        arena.element_count(),
        "one slot per element"
    );

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    assert!(!all.is_empty(), "the document laid out");

    // Layout-generated boxes must not claim an element; a text run names the element
    // whose character data shaped it.
    check_fragment_kinds(&document, &all);

    // The document's text runs, in fragment pre-order, name their owning element.
    let mut expected_owners = Vec::new();
    for id in ["b", "d", "cell"] {
        let slot = document
            .get_element_by_id(id)?
            .ok_or_else(|| missing(&format!("no #{id}")))?;
        expected_owners.push(slot);
    }
    assert_eq!(
        text_owner_slots(&all),
        expected_owners,
        "text runs name their owner"
    );

    // Element boxes, in fragment pre-order, name the arena's elements in the same order.
    // No float, multicol, or inline element is in this document, so each element produces
    // exactly one box and the two pre-orders coincide. Text runs are excluded: they repeat
    // the slot of the element that owns them.
    let mut seen = Vec::new();
    for fragment in all
        .iter()
        .filter(|fragment| !matches!(fragment.kind, FragmentKind::Text))
    {
        let Some(node) = fragment.node else {
            continue;
        };
        assert!(
            arena.node_slots().contains(&node),
            "{node:?} comes from the arena"
        );
        assert_eq!(
            document.node_type(node)?,
            1,
            "{node:?} is an element, never a text run"
        );
        seen.push(node);
    }
    assert_eq!(seen, element_slots, "element boxes in arena pre-order");

    // Spot-check the mapping by DOM id: id -> box kind -> slot.
    for (id, kind) in [
        ("a", FragmentKind::Block),
        ("b", FragmentKind::Block),
        ("c", FragmentKind::Block),
        ("d", FragmentKind::Block),
        ("table", FragmentKind::Table),
        ("row", FragmentKind::TableRow),
        ("cell", FragmentKind::TableCell),
    ] {
        let slot = document
            .get_element_by_id(id)?
            .ok_or_else(|| missing(&format!("no #{id}")))?;
        let fragment = all
            .iter()
            .find(|fragment| fragment.node == Some(slot))
            .ok_or_else(|| missing(&format!("#{id} has no element fragment")))?;
        assert_eq!(fragment.kind, kind, "#{id} box kind");
    }

    // The document element is the root box, so fragment 0 and the DOM element agree.
    assert_eq!(
        result.fragment_tree.root.node,
        element_slots.first().copied(),
        "the root box is the document element"
    );
    Ok(())
}

/// A text run names the element that owns its character data, not an ancestor.
///
/// Layout emits one `Text` fragment per shaped run, so a paragraph with a nested
/// inline produces three runs: the paragraph's own text, the `em`'s text, and the
/// paragraph's text again. Each fragment carries the slot of the element whose
/// computed style shaped it. Line boxes stay layout-generated and anonymous.
#[test]
fn text_runs_name_the_element_that_owns_them() -> TestResult {
    let (document, arena) = arena("<html><body><p id=para>a <em id=em>b</em> c</p></body></html>")?;
    assert_eq!(
        arena.text_count(),
        3,
        "runs before, inside, and after the em"
    );

    let para = document
        .get_element_by_id("para")?
        .ok_or_else(|| missing("no para"))?;
    let em = document
        .get_element_by_id("em")?
        .ok_or_else(|| missing("no em"))?;

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);

    let text: Vec<&Fragment> = all
        .iter()
        .copied()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .collect();
    assert_eq!(text.len(), 3, "one text fragment per run");
    let nodes: Vec<Option<NodeSlot>> = text.iter().map(|fragment| fragment.node).collect();
    assert_eq!(
        nodes,
        [Some(para), Some(em), Some(para)],
        "paragraph, em, paragraph"
    );
    assert!(
        text.windows(2).all(|pair| pair[0].rect.x < pair[1].rect.x),
        "runs press left to right in source order"
    );

    for fragment in all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Line))
    {
        assert_eq!(
            fragment.node, None,
            "a line box has no owning element at {:?}",
            fragment.rect
        );
    }
    Ok(())
}

/// Text directly inside a block keeps the block's slot when layout has to wrap the
/// block's inline run in an anonymous block; the wrapper itself stays anonymous.
#[test]
fn anonymous_block_text_keeps_the_block_slot() -> TestResult {
    let (document, arena) =
        arena("<html><body><div id=outer>lead<div id=inner>inner</div>tail</div></body></html>")?;
    let outer = document
        .get_element_by_id("outer")?
        .ok_or_else(|| missing("no outer"))?;
    let inner = document
        .get_element_by_id("inner")?
        .ok_or_else(|| missing("no inner"))?;

    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);

    let text_nodes: Vec<Option<NodeSlot>> = all
        .iter()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::Text))
        .map(|fragment| fragment.node)
        .collect();
    assert_eq!(
        text_nodes,
        [Some(outer), Some(inner), Some(outer)],
        "the block owns the text around its nested block"
    );

    let wrappers: Vec<&Fragment> = all
        .iter()
        .copied()
        .filter(|fragment| matches!(fragment.kind, FragmentKind::AnonymousBlock))
        .collect();
    assert_eq!(wrappers.len(), 2, "one wrapper per inline run");
    for wrapper in wrappers {
        assert_eq!(wrapper.node, None, "the wrapper has no element");
    }
    Ok(())
}

/// Spec: WHATWG HTML §4.10.5.1.6, password state, and §4.10.5.1.17, file upload.
#[test]
fn controls_project_display_text_without_private_values_or_dom_children() -> TestResult {
    let (document, tree) = arena(
        "<html><body><input id=p type=password value='sëcret'><input type=file value='secret.txt' multiple><input type=text value=ok><textarea>typed</textarea></body></html>",
    )?;
    let root = tree.root();
    let mut texts = Vec::new();
    text_runs(&root, &mut texts);
    assert_eq!(
        texts,
        ["••••••", "Choose Files", " No files chosen", "ok", "typed"]
    );
    let field = document
        .get_element_by_id("p")?
        .ok_or("missing password field")?;
    assert_eq!(document.first_child(field)?, None);
    Ok(())
}

/// CSS 2.2 §17.2.1. Anonymous boxes are not DOM elements. The generated
/// row and cell must not inherit the parent's sizing or background.
#[test]
fn table_fixup_groups_adjacent_improper_children_and_preserves_text_order() -> TestResult {
    let (_, arena) = built(
        "<main> \n <div>ab<span>cd</span> e<i>f</i>g</div> <section>h</section> </main>",
        "main {display:table} div {display:table-row; color:green; width:200px; background:red}
         i {display:table-cell} section {display:table-row-group; color:teal}",
    )?;
    let root = arena.root();
    let mut runs = Vec::new();
    text_runs(&root, &mut runs);
    assert_eq!(runs, ["ab", "cd", " e", "f", "g", "h"]);
    let mut boxes = Vec::new();
    collect_anonymous_boxes(&root, &mut boxes);
    let properties = |name: &str| {
        boxes
            .iter()
            .map(|b| {
                b.style
                    .get(name)
                    .map(ae_style::computed::PropertyValue::serialize)
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        properties("display"),
        ["table-cell", "table-cell", "table-row", "table-cell"]
    );
    assert_eq!(
        properties("color"),
        [
            "rgb(0, 128, 0)",
            "rgb(0, 128, 0)",
            "rgb(0, 128, 128)",
            "rgb(0, 128, 128)"
        ]
    );
    assert!(
        boxes
            .iter()
            .all(|b| b.style.get("width").is_none() && b.style.get("background-color").is_none())
    );
    let result = arena.layout(&ConstraintSpace::horizontal(400.0))?;
    let mut all = Vec::new();
    fragments(&result.fragment_tree.root, &mut all);
    let cells: Vec<_> = all
        .iter()
        .filter(|f| f.kind == FragmentKind::TableCell)
        .collect();
    assert_eq!(cells.len(), 4);
    assert!(cells[0].rect.x < cells[1].rect.x && cells[1].rect.x < cells[2].rect.x);
    assert!(cells[3].rect.y > cells[0].rect.y);
    Ok(())
}

fn collect_anonymous_boxes<'a>(element: &'a ElementNode<'a>, boxes: &mut Vec<&'a ElementNode<'a>>) {
    if element.node.is_none() {
        boxes.push(element);
    }
    for child in &element.children {
        if let Node::Element(child) = child {
            collect_anonymous_boxes(child, boxes);
        }
    }
}

/// CSS Display 3 §2.5 and CSS 2.2 §17.2.1. Recompute anonymous parents
/// from the flattened children on every mutation, including a hidden run.
#[test]
fn misparented_table_parts_regroup_when_contents_changes() -> TestResult {
    let mut document = Document::new()?;
    document.set_document_html(
        "<main><div id=wrap><i>A</i> \n <i>B</i></div> <i>C</i>text<i>D</i></main>",
    )?;
    let wrapper = document
        .get_element_by_id("wrap")?
        .ok_or_else(|| missing("no wrapper"))?;
    for (display, expected, runs) in [
        (
            "contents",
            vec!["table", "table-row", "table", "table-row"],
            vec!["A", "B", "C", "text", "D"],
        ),
        (
            "none",
            vec!["table", "table-row", "table", "table-row"],
            vec![" ", "C", "text", "D"],
        ),
        (
            "inline",
            vec![
                "inline-table",
                "table-row",
                "table",
                "table-row",
                "table",
                "table-row",
            ],
            vec!["A", "B", " ", "C", "text", "D"],
        ),
        (
            "contents",
            vec!["table", "table-row", "table", "table-row"],
            vec!["A", "B", "C", "text", "D"],
        ),
    ] {
        document.set_attribute(wrapper, "style", &format!("display:{display}"))?;
        let styles = RenderTree::build_with_sheets(
            &document,
            &[Stylesheet::parse("i { display:table-cell }")],
        );
        let arena = LayoutArena::build(&document, &styles, fonts()?)?;
        let root = arena.root();
        let mut boxes = Vec::new();
        collect_anonymous_boxes(&root, &mut boxes);
        let roles: Vec<_> = boxes
            .iter()
            .filter_map(|b| {
                b.style
                    .get("display")
                    .map(ae_style::computed::PropertyValue::serialize)
            })
            .collect();
        assert_eq!(roles, expected, "{display}");
        let mut actual = Vec::new();
        text_runs(&root, &mut actual);
        assert_eq!(actual, runs, "{display}");
        arena.layout(&ConstraintSpace::horizontal(400.0))?;
    }
    Ok(())
}

/// CSS 2.2 §12.4. A single bare counter name is still a counter action even
/// though computed-value canonicalization represents it as one keyword.
#[test]
fn bare_counter_names_reset_and_increment_before_generated_content() -> TestResult {
    let (_document, arena) = built(
        "<html><body><div class=cell></div><div class=cell></div></body></html>",
        "body { counter-reset: n; } .cell { counter-increment: n; } .cell::before { content: counter(n); }",
    )?;
    let root = arena.root();
    let mut runs = Vec::new();
    text_runs(&root, &mut runs);
    assert_eq!(runs, ["1", "2"]);
    Ok(())
}

/// Spec: SVG 2 §6.2 & CSS Cascade 4 §6 — standalone `.svg` `<style>` blocks
/// apply class/type/id rules with CSS specificity and `!important` precedence
/// ahead of presentation attributes and behind inline `style=""`.
#[test]
fn standalone_svg_style_element_applies_class_and_cascade_rules() -> TestResult {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40">
        <defs>
            <style>
                path { fill: #111111; }
                .cls-4 { fill: #005382; }
                .imp { fill: #22aa44 !important; }
            </style>
        </defs>
        <path class="cls-4" fill="#999999" d="M0 0 H10 V10 H0 Z"/>
        <path class="cls-4" style="fill: #d33a2c" d="M20 0 H30 V10 H20 Z"/>
        <path class="imp" style="fill: #d33a2c" d="M40 0 H50 V10 H40 Z"/>
    </svg>"##;
    let (w, h, draws) = ae_runtime::dom::svg::rasterizable_svg_draws(svg)
        .ok_or_else(|| missing("standalone SVG failed to decode"))?;
    assert_eq!((w, h), (100, 40));
    let fills: Vec<[u8; 4]> = draws
        .iter()
        .filter_map(|draw| match draw {
            ae_layout::SvgDraw::Path(path) => match path.fill {
                Some((ae_layout::SvgPaint::Solid(color), _, _)) => Some(color.to_u8_rgba()),
                _ => None,
            },
            ae_layout::SvgDraw::Fill(fill) => match fill.paint {
                ae_layout::SvgPaint::Solid(color) => Some(color.to_u8_rgba()),
                ae_layout::SvgPaint::Linear(_) => None,
            },
            ae_layout::SvgDraw::Text(_) => None,
        })
        .collect();
    assert_eq!(
        fills,
        vec![
            [0x00, 0x53, 0x82, 0xff], // .cls-4 beats `path` and presentation attr
            [0xd3, 0x3a, 0x2c, 0xff], // inline style beats .cls-4
            [0x22, 0xaa, 0x44, 0xff], // !important stylesheet rule beats normal inline
        ]
    );
    Ok(())
}

/// Spec: WHATWG HTML §4.8.9 & §15.5.4 — `<video>` lays out as a replaced
/// element using its `width`/`height` attributes or the 300x150 default size.
#[test]
fn video_element_uses_width_height_or_default_replaced_size() -> TestResult {
    let (doc, arena) = built(
        "<!doctype html><video id=\"sized\" width=\"250\" height=\"159\"></video>\
         <video id=\"bare\"></video>",
        "body { margin: 0; }",
    )?;
    let sized = doc
        .get_element_by_id("sized")?
        .ok_or_else(|| missing("no sized video"))?;
    let bare = doc
        .get_element_by_id("bare")?
        .ok_or_else(|| missing("no bare video"))?;
    let laid = arena.layout(&ConstraintSpace::horizontal(800.0))?;
    let mut all = Vec::new();
    fragments(&laid.fragment_tree.root, &mut all);
    let sized_rect = all
        .iter()
        .find(|f| f.node == Some(sized))
        .ok_or_else(|| missing("sized video fragment"))?
        .rect;
    let bare_rect = all
        .iter()
        .find(|f| f.node == Some(bare))
        .ok_or_else(|| missing("bare video fragment"))?
        .rect;
    assert!(near(sized_rect.width, 250.0) && near(sized_rect.height, 159.0));
    assert!(near(bare_rect.width, 300.0) && near(bare_rect.height, 150.0));
    Ok(())
}

/// Spec: CSS Lists and Counters Level 3 §5.2 — `counter-increment` on a
/// `::before` / `::after` pseudo-element applies before its `content`
/// property evaluates `counter()`.
#[test]
fn pseudo_element_counter_increment_applies_before_content_evaluation() -> TestResult {
    let (_doc, arena) = built(
        "<!doctype html><pre><code><span class=\"line\">a</span><span class=\"line\">b</span><span class=\"line\">c</span></code></pre>",
        "code { counter-reset: line; }\
         code > .line::after { content: counter(line); counter-increment: line; }",
    )?;
    let root = arena.root();
    let mut runs = Vec::new();
    text_runs(&root, &mut runs);
    assert_eq!(runs, ["a", "1", "b", "2", "c", "3"]);
    Ok(())
}
