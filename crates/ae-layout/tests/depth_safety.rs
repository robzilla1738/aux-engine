//! Depth-safety regression tests for layout and Drop on an explicit 8 MiB stack thread.

use ae_base::{NodeSlot, stack};
use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, Node, layout};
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

fn build_chain<'a>(
    tag: &'a str,
    style: &'a ComputedStyle,
    depth: usize,
) -> Result<ElementNode<'a>, String> {
    let mut node = ElementNode {
        name: tag,
        style,
        node: Some(NodeSlot::new(
            u32::try_from(depth).map_err(|e| e.to_string())?,
            1,
        )),
        first_line: None,
        marker: None,
        children: vec![Node::Text("x")],
    };
    for i in (0..depth).rev() {
        node = ElementNode {
            name: tag,
            style,
            node: Some(NodeSlot::new(
                u32::try_from(i).map_err(|e| e.to_string())?,
                1,
            )),
            first_line: None,
            marker: None,
            children: vec![Node::Element(node)],
        };
    }
    Ok(node)
}

#[test]
fn layout_1k_and_10k_deep_trees_do_not_overflow_8mib_stack() -> TestResult {
    let cases: [(&str, &[(&str, &str)]); 6] = [
        ("div", &[("display", "block")]),
        ("span", &[("display", "inline")]),
        ("div", &[("display", "flex")]),
        ("div", &[("display", "grid")]),
        ("table", &[("display", "table")]),
        ("g", &[("display", "block")]),
    ];
    for depth in [1_000, 10_000] {
        for (tag, decls) in cases {
            let owned_decls: Vec<(String, String)> = decls
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            run_on_8mib(move || {
                let pairs: Vec<(&str, &str)> = owned_decls
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let style = style_of(&pairs);
                let fonts = FontSet::new(vec![builtin_face().map_err(|e| e.to_string())?]);
                let root = build_chain(tag, &style, depth)?;
                let constraint = ConstraintSpace::horizontal(800.0);
                // Must return Ok or structured LayoutError — never abort.
                let result = layout(&root, &fonts, &constraint);
                drop(result);
                drop(root);
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[test]
fn shallow_layout_still_succeeds_under_stack_guard() -> TestResult {
    run_on_8mib(|| {
        let style = style_of(&[("display", "block")]);
        let fonts = FontSet::new(vec![builtin_face().map_err(|e| e.to_string())?]);
        let root = build_chain("div", &style, 100)?;
        let result = layout(&root, &fonts, &ConstraintSpace::horizontal(800.0))
            .map_err(|e| format!("expected shallow depth-100 layout to succeed: {e}"))?;
        drop(result);
        drop(root);
        Ok(())
    })
}
