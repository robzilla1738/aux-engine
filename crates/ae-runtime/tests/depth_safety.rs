//! Depth-safety regression tests for DOM -> `RenderTree` -> `LayoutArena` -> layout on an explicit 8 MiB stack.

use std::sync::Arc;

use ae_base::stack;
use ae_css::stylesheet::Stylesheet;
use ae_dom::Document;
use ae_layout::ConstraintSpace;
use ae_render_tree::RenderTree;
use ae_runtime::dom::layout_tree::LayoutArena;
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

fn nested_markup(tag: &str, depth: usize, svg: bool) -> String {
    if svg {
        format!(
            "<!doctype html><html><body><svg>{}x{}</svg></body></html>",
            "<g>".repeat(depth),
            "</g>".repeat(depth),
        )
    } else {
        format!(
            "<!doctype html><html><body>{}x{}</body></html>",
            format!("<{tag}>").repeat(depth),
            format!("</{tag}>").repeat(depth),
        )
    }
}

fn run_pipeline(document: &Document, css: &str) -> TestResult {
    let styles = if css.is_empty() {
        RenderTree::build(document)
    } else {
        RenderTree::build_with_sheets(document, &[Stylesheet::parse(css)])
    };
    let fonts = Arc::new(FontSet::new(vec![
        builtin_face().map_err(|e| e.to_string())?,
    ]));
    let Ok(arena) = LayoutArena::build(document, &styles, fonts) else {
        return Ok(());
    };
    if let Ok(laid_out) = arena.layout(&ConstraintSpace::horizontal(800.0)) {
        drop(laid_out);
    }
    let view = arena.root();
    drop(view);
    drop(arena);
    Ok(())
}

#[test]
fn parsed_html_300_350_1k_10k_do_not_overflow_8mib_stack() -> TestResult {
    let cases = [
        ("div", "", false),
        ("span", "", false),
        ("div", "div { display: flex; }", false),
        ("div", "div { display: grid; }", false),
        ("table", "", false),
        ("g", "", true),
    ];
    for depth in [300, 350, 1_000, 10_000] {
        for (tag, css, svg) in cases {
            let markup = nested_markup(tag, depth, svg);
            let css = css.to_owned();
            run_on_8mib(move || {
                let mut document = Document::new().map_err(|e| e.to_string())?;
                document
                    .set_document_html(&markup)
                    .map_err(|e| e.to_string())?;
                run_pipeline(&document, &css)
            })?;
        }
    }
    Ok(())
}

#[test]
fn programmatic_dom_1k_and_10k_do_not_overflow_8mib_stack() -> TestResult {
    let cases = [
        ("div", ""),
        ("span", ""),
        ("div", "div { display: flex; }"),
        ("div", "div { display: grid; }"),
        ("table", ""),
        ("g", ""),
    ];
    for depth in [1_000, 10_000] {
        for (tag, css) in cases {
            let tag = tag.to_owned();
            let css = css.to_owned();
            run_on_8mib(move || {
                let mut document = Document::new().map_err(|e| e.to_string())?;
                let root = document.root();
                let mut parent = document.create_element("html").map_err(|e| e.to_string())?;
                document
                    .append_child(root, parent)
                    .map_err(|e| e.to_string())?;
                for _ in 0..depth {
                    let child = document.create_element(&tag).map_err(|e| e.to_string())?;
                    document
                        .append_child(parent, child)
                        .map_err(|e| e.to_string())?;
                    parent = child;
                }
                let text = document.create_text("x").map_err(|e| e.to_string())?;
                document
                    .append_child(parent, text)
                    .map_err(|e| e.to_string())?;
                run_pipeline(&document, &css)
            })?;
        }
    }
    Ok(())
}

#[test]
fn shallow_div_document_lays_out_cleanly() -> TestResult {
    let markup = nested_markup("div", 100, false);
    run_on_8mib(move || {
        let mut document = Document::new().map_err(|e| e.to_string())?;
        document
            .set_document_html(&markup)
            .map_err(|e| e.to_string())?;
        let styles = RenderTree::build(&document);
        let fonts = Arc::new(FontSet::new(vec![
            builtin_face().map_err(|e| e.to_string())?,
        ]));
        let arena = LayoutArena::build(&document, &styles, fonts).map_err(|e| e.to_string())?;
        let result = arena
            .layout(&ConstraintSpace::horizontal(800.0))
            .map_err(|e| format!("expected 100-div layout to succeed: {e}"))?;
        drop(result);
        drop(arena);
        Ok(())
    })
}

#[test]
fn deep_inside_markers_and_first_letter_do_not_overflow_8mib_stack() -> TestResult {
    for depth in [1_000, 10_000] {
        run_on_8mib(move || {
            let mut document = Document::new().map_err(|e| e.to_string())?;
            let root = document.root();
            let html = document.create_element("html").map_err(|e| e.to_string())?;
            document
                .append_child(root, html)
                .map_err(|e| e.to_string())?;
            let mut parent = document.create_element("ol").map_err(|e| e.to_string())?;
            document
                .append_child(html, parent)
                .map_err(|e| e.to_string())?;
            for _ in 0..depth {
                let child = document.create_element("span").map_err(|e| e.to_string())?;
                document
                    .append_child(parent, child)
                    .map_err(|e| e.to_string())?;
                parent = child;
            }
            let text = document.create_text("Hello").map_err(|e| e.to_string())?;
            document
                .append_child(parent, text)
                .map_err(|e| e.to_string())?;
            run_pipeline(
                &document,
                "ol { display: list-item; list-style-position: inside; } ol::first-letter { color: green; }",
            )
        })?;
    }
    Ok(())
}
