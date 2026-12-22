//! Depth-safety regression test for 1,000- and 10,000-deep ES module graphs on an 8 MiB stack.

use ae_base::stack;
use ae_js_vm::Realm;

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
fn module_graph_1k_and_10k_deep_evaluate_on_8mib_stack() -> TestResult {
    for depth in [1_000usize, 10_000usize] {
        run_on_8mib(move || {
            let mut modules = Vec::with_capacity(depth + 2);
            for i in 0..depth {
                modules.push((
                    format!("https://example.test/m{i}.js"),
                    format!("export {{ value }} from './m{}.js';", i + 1),
                ));
            }
            modules.push((
                format!("https://example.test/m{depth}.js"),
                "export const value = 42;".to_owned(),
            ));
            modules.push((
                "https://example.test/entry.js".to_owned(),
                "import { value } from './m0.js'; globalThis.__v = value;".to_owned(),
            ));
            let mut vm = Realm::new().map_err(|e| e.to_string())?;
            vm.eval_modules(&modules, "https://example.test/entry.js")
                .map_err(|e| format!("depth {depth} entry failed: {e}"))?;
            let val = vm.eval("globalThis.__v").map_err(|e| e.to_string())?;
            assert_eq!(val.value, "42", "expected 42 at depth {depth}");
            Ok(())
        })?;
    }
    Ok(())
}
