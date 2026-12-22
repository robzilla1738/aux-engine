//! Headless render resilience tests for unsupported layout values and 10,000-deep documents.

use ae_base::stack;
use ae_shell_headless::render::{RenderOptions, render_html};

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

#[test]
fn unsupported_layout_values_fall_back_and_are_counted() -> TestResult {
    let html = r#"<!doctype html>
<html>
<head>
<style>
  .bad { column-count: 2; column-rule-style: dotted; }
  .sticky-inline { display: inline; position: sticky; }
  .ok { width: 40px; height: 24px; background: green; }
</style>
</head>
<body>
  <div class="bad"><span class="sticky-inline">x</span></div>
  <div class="ok"></div>
</body>
</html>"#;
    let options = RenderOptions::new(320.0);
    let page = render_html(html, &options)
        .map_err(|e| format!("expected unsupported layout value to fall back: {e}"))?;
    assert!(
        page.diagnostics.unsupported_layout_values > 0,
        "expected unsupported_layout_values > 0, got {}",
        page.diagnostics.unsupported_layout_values
    );
    assert_ne!(page.png.len(), 0);
    Ok(())
}

#[test]
fn deep_10k_documents_render_without_layout_error_or_abort_on_8mib_stack() -> TestResult {
    let cases = [
        ("div", ""),
        ("span", ""),
        ("div", "div { display: flex; }"),
        ("div", "div { display: grid; }"),
        ("table", ""),
    ];
    for (tag, css) in cases {
        let open = format!("<{tag}>").repeat(10_000);
        let close = format!("</{tag}>").repeat(10_000);
        let html = format!(
            "<!doctype html><html><head><style>{css}</style></head><body>{open}x{close}</body></html>"
        );
        run_on_8mib(move || {
            let options = RenderOptions::new(800.0);
            let page = render_html(&html, &options)
                .map_err(|e| format!("10k <{tag}> ({css}) failed: {e}"))?;
            assert_ne!(page.png.len(), 0);
            Ok(())
        })?;
    }
    Ok(())
}
