//! What a laid-out page keeps for each character of its text.

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_layout::{
    ConstraintSpace, ElementNode, Fragment, FragmentKind, LayoutReuse, Node, ShapeImageMap,
    layout_reusing,
};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

fn style(declarations: &str) -> Arc<ComputedStyle> {
    let mut properties = ae_style::PropertyMap::default();
    for declaration in declarations.split(';') {
        if let Some((name, value)) = declaration.split_once(':') {
            properties.insert(
                name,
                compute_value(name, &parse_component_values_str(value)),
            );
        }
    }
    Arc::new(ComputedStyle {
        properties,
        ..ComputedStyle::default()
    })
}

/// Words that never repeat, so nothing is shared between lines.
fn words(count: usize) -> String {
    (0..count)
        .map(|index| format!("w{:x}", index * 48_271 + 7))
        .collect::<Vec<_>>()
        .join(" ")
}

fn text_fragments<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
    if matches!(fragment.kind, FragmentKind::Text) {
        out.push(fragment);
    }
    for child in &fragment.children {
        text_fragments(child, out);
    }
}

fn lay_out(declarations: &str, text: &str) -> Result<(Fragment, LayoutReuse), String> {
    let fonts = Arc::new(FontSet::new(vec![
        builtin_face().map_err(|error| error.to_string())?,
    ]));
    let block = style(declarations);
    let root = ElementNode {
        name: "div",
        style: &block,
        node: Some(NodeSlot::new(1, 1)),
        first_line: None,
        marker: None,
        children: vec![Node::Text(text)],
    };
    let reuse = LayoutReuse::default();
    let result = layout_reusing(
        &root,
        &fonts,
        &ConstraintSpace::horizontal(800.0),
        &ShapeImageMap::new(),
        vec![Arc::clone(&block)],
        &reuse,
    )
    .map_err(|error| error.to_string())?;
    Ok((result.fragment_tree.root, reuse))
}

#[test]
fn a_paragraph_keeps_a_few_bytes_of_shaping_and_exact_glyphs_per_character() -> Result<(), String> {
    let text = words(4000);
    let (root, reuse) = lay_out("display:block", &text)?;
    let held = reuse.retained_shape_bytes();
    assert!(
        held <= text.len() * 16,
        "{held} bytes of shaping kept for {} characters",
        text.len()
    );
    let mut fragments = Vec::new();
    text_fragments(&root, &mut fragments);
    let glyphs: usize = fragments.iter().map(|run| run.glyphs.len()).sum();
    assert!(glyphs > text.len() / 2, "{glyphs} glyphs laid out");
    for run in fragments {
        assert_eq!(run.glyphs.capacity(), run.glyphs.len(), "unused glyph room");
        assert!(run.emphasis_marks.is_empty(), "marks nobody asked for");
    }
    Ok(())
}

#[test]
fn emphasis_marks_are_placed_when_the_style_asks_for_them() -> Result<(), String> {
    let (root, _) = lay_out("display:block;text-emphasis-style:filled dot", "ab cd")?;
    let mut fragments = Vec::new();
    text_fragments(&root, &mut fragments);
    let marks: usize = fragments.iter().map(|run| run.emphasis_marks.len()).sum();
    assert_eq!(marks, 4);
    Ok(())
}

/// A page holds one of these for every glyph it lays out.
#[test]
fn a_positioned_glyph_is_forty_bytes() {
    assert!(std::mem::size_of::<ae_layout::PositionedGlyph>() <= 40);
}
