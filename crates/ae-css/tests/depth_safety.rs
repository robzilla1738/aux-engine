//! Depth-safety regression tests for nested CSS rules on an explicit 8 MiB stack thread.

use ae_base::stack;
use ae_css::{Stylesheet, parser::parse_stylesheet_rules_with_meta};

const STACK_BYTES: usize = 8 * 1024 * 1024;

type TestResult = Result<(), String>;

fn run_on_8mib<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            stack::declare_thread(STACK_BYTES);
            work()
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "8 MiB test thread panicked or aborted".to_owned())
}

#[test]
fn nested_css_rules_1k_and_10k_do_not_overflow_8mib_stack() -> TestResult {
    for depth in [1_000, 10_000] {
        let css = format!(
            "{}color: green;{}",
            "div { ".repeat(depth),
            " }".repeat(depth),
        );
        let capped = run_on_8mib(move || {
            let (raw_rules, was_capped) = parse_stylesheet_rules_with_meta(&css);
            drop(raw_rules);
            let sheet = Stylesheet::parse(&css);
            drop(sheet);
            was_capped
        })?;
        assert!(
            capped,
            "expected nesting depth cap to trigger at depth {depth}"
        );
    }
    Ok(())
}
