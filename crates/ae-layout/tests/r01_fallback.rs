//! Regression tests for tolerant layout fallback and counting.

use std::sync::Arc;

use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, LayoutReuse, Node, layout, layout_tolerant_reusing};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

type TestResult = Result<(), String>;

fn style_of(pairs: &[(&str, &str)]) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    for (name, value) in pairs {
        properties.insert(
            (*name).to_owned(),
            compute_value(name, &parse_component_values_str(value)),
        );
    }
    ComputedStyle {
        properties,
        had_invalid_var: false,
        ..ComputedStyle::default()
    }
}

#[test]
fn tolerant_layout_falls_back_and_counts_unsupported_values() -> TestResult {
    let root_style = style_of(&[("display", "block")]);
    let bad_style = style_of(&[("display", "inline"), ("position", "sticky")]);
    let good_style = style_of(&[("display", "block"), ("height", "24px")]);
    let root = ElementNode {
        name: "div",
        style: &root_style,
        node: None,
        first_line: None,
        marker: None,
        children: vec![
            Node::Element(ElementNode {
                name: "span",
                style: &bad_style,
                node: None,
                first_line: None,
                marker: None,
                children: vec![Node::Text("sticky")],
            }),
            Node::Element(ElementNode {
                name: "div",
                style: &good_style,
                node: None,
                first_line: None,
                marker: None,
                children: vec![Node::Text("sibling")],
            }),
        ],
    };
    let fonts = Arc::new(FontSet::new(vec![
        builtin_face().map_err(|e| e.to_string())?,
    ]));
    let constraint = ConstraintSpace::horizontal(800.0);

    // Strict mode still reports the unsupported value.
    assert!(layout(&root, &fonts, &constraint).is_err());

    // Tolerant mode succeeds, counts the fallback, and keeps sibling layout intact.
    let result = layout_tolerant_reusing(
        &root,
        &fonts,
        &constraint,
        &ae_layout::ShapeImageMap::new(),
        Vec::new(),
        &LayoutReuse::default(),
    )
    .map_err(|e| format!("tolerant layout unexpectedly failed: {e}"))?;
    assert!(
        result.unsupported_values > 0,
        "expected unsupported_values > 0, got {}",
        result.unsupported_values
    );
    assert!(
        result.fragment_tree.root.rect.height >= 24.0,
        "expected sibling height >= 24.0, got {}",
        result.fragment_tree.root.rect.height
    );
    Ok(())
}
