//! Depth-safety regression tests for display-list building on an explicit 8 MiB stack thread.

use std::sync::Arc;

use ae_base::stack;
use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, FragmentTree, layout};
use ae_paint::{DisplayListBuilder, StyleMap, fragment_slot};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

const STACK_BYTES: usize = 8 * 1024 * 1024;

type TestResult = Result<(), String>;

fn run_on_8mib(work: impl FnOnce() -> TestResult + Send + 'static) -> TestResult {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            stack::declare_thread(STACK_BYTES);
            work()
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "8 MiB test thread panicked or aborted".to_owned())?
}

fn block_style() -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    properties.insert(
        "display".to_owned(),
        compute_value("display", &parse_component_values_str("block")),
    );
    properties.insert(
        "background-color".to_owned(),
        compute_value("background-color", &parse_component_values_str("red")),
    );
    properties.insert(
        "width".to_owned(),
        compute_value("width", &parse_component_values_str("10px")),
    );
    properties.insert(
        "height".to_owned(),
        compute_value("height", &parse_component_values_str("10px")),
    );
    ComputedStyle {
        properties,
        had_invalid_var: false,
        ..ComputedStyle::default()
    }
}

fn deep_fragment_tree(depth: usize) -> Result<FragmentTree, String> {
    let style = block_style();
    let fonts = FontSet::new(vec![builtin_face().map_err(|e| e.to_string())?]);
    let unit = ElementNode {
        name: "div",
        style: &style,
        node: None,
        first_line: None,
        marker: None,
        children: Vec::new(),
    };
    let leaf = layout(&unit, &fonts, &ConstraintSpace::horizontal(800.0))
        .map_err(|e| e.to_string())?
        .fragment_tree
        .root;
    let mut root = leaf.clone();
    for _ in 0..depth {
        let mut parent = leaf.clone();
        parent.children = vec![root];
        root = parent;
    }
    Ok(FragmentTree { root })
}

#[test]
fn display_list_builder_1k_and_10k_deep_does_not_overflow_8mib_stack() -> TestResult {
    for depth in [1_000, 10_000] {
        run_on_8mib(move || {
            let tree = deep_fragment_tree(depth)?;
            let mut styles = StyleMap::new();
            let style = Arc::new(block_style());
            for i in 0..=depth {
                styles.insert(
                    fragment_slot(u32::try_from(i).map_err(|e| e.to_string())?),
                    Arc::clone(&style),
                );
            }
            let mut builder = DisplayListBuilder::new(&tree, &styles);
            let list = builder.build();
            assert_ne!(list.items.len(), 0);
            drop(list);
            drop(builder);
            drop(tree);
            Ok(())
        })?;
    }
    Ok(())
}
