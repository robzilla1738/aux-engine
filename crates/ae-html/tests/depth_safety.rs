//! Depth-safety regression tests on an explicit 8 MiB stack thread.

use ae_base::stack;
use ae_html::{HtmlDocument, Namespace, parse_document, serialize_document};

const STACK_BYTES: usize = 8 * 1024 * 1024;

type TestResult = Result<(), String>;

fn run_on_8mib<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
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

fn max_depth(doc: &HtmlDocument) -> usize {
    let mut best = 0_usize;
    let mut stack = vec![(doc.root(), 0_usize)];
    while let Some((slot, depth)) = stack.pop() {
        best = best.max(depth);
        for child in doc.children(slot) {
            stack.push((child, depth + 1));
        }
    }
    best
}

fn nested_html(tag: &str, depth: usize) -> String {
    format!(
        "<!doctype html><html><body>{}x{}</body></html>",
        format!("<{tag}>").repeat(depth),
        format!("</{tag}>").repeat(depth),
    )
}

#[test]
fn html_parser_caps_open_element_depth_at_512_for_1k_and_10k() -> TestResult {
    for depth in [1_000, 10_000] {
        for tag in ["div", "span", "table"] {
            let input = nested_html(tag, depth);
            let result = run_on_8mib(move || {
                let parsed = parse_document(&input).map_err(|e| e.to_string())?;
                let d = max_depth(&parsed.document);
                let _ser = serialize_document(&parsed.document);
                let _dump = parsed.document.html5lib_tree_dump();
                Ok(d)
            })?;
            assert!(
                result <= 512,
                "expected parser depth <= 512 for {depth} nested <{tag}>, got {result}"
            );
        }

        let svg = format!(
            "<!doctype html><html><body><svg>{}x{}</svg></body></html>",
            "<g>".repeat(depth),
            "</g>".repeat(depth),
        );
        let result = run_on_8mib(move || {
            let parsed = parse_document(&svg).map_err(|e| e.to_string())?;
            let d = max_depth(&parsed.document);
            let _ser = serialize_document(&parsed.document);
            let _dump = parsed.document.html5lib_tree_dump();
            Ok(d)
        })?;
        assert!(
            result <= 512,
            "expected parser depth <= 512 for {depth} nested SVG <g>, got {result}"
        );
    }
    Ok(())
}

#[test]
fn serializer_and_tree_dump_handle_10k_programmatic_dom_on_8mib_stack() -> TestResult {
    for depth in [1_000, 10_000] {
        run_on_8mib(move || {
            let mut doc = HtmlDocument::new();
            let mut parent = doc.root();
            for _ in 0..depth {
                let child = doc
                    .create_element(Namespace::Html, "div", Vec::new())
                    .ok_or_else(|| "failed to allocate div".to_owned())?;
                doc.append_child(parent, child);
                parent = child;
            }
            let text = doc
                .create_text("x".to_owned())
                .ok_or_else(|| "failed to allocate text".to_owned())?;
            doc.append_child(parent, text);

            let serialized = serialize_document(&doc);
            assert!(serialized.contains('x'));
            let dumped = doc.html5lib_tree_dump();
            assert!(dumped.contains("\"x\""));
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn declarative_shadow_templates_capped_at_512() -> TestResult {
    let depth = 5_000;
    let input = format!(
        "<!doctype html><html><body>{}x{}</body></html>",
        "<div><template shadowrootmode=open>".repeat(depth),
        "</template></div>".repeat(depth),
    );
    let result = run_on_8mib(move || {
        let parsed = parse_document(&input).map_err(|e| e.to_string())?;
        let d = max_depth(&parsed.document);
        let _ser = serialize_document(&parsed.document);
        let _dump = parsed.document.html5lib_tree_dump();
        Ok(d)
    })?;
    assert!(
        result <= 512,
        "expected declarative shadow root depth <= 512, got {result}"
    );
    Ok(())
}
