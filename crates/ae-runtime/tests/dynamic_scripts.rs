//! Dynamic classic script insertion and `document.currentScript` through the
//! public window API.
//!
//! Spec: WHATWG HTML §4.12.1 (prepare the script element), §4.12.2 (create a
//! classic script), and §8.1.7.3 (load ordering).
//!
//! The in-crate unit tests cover the remaining ordering cases (`defer`,
//! `async`, module skips, and the `load`/`error` events); these tests exercise
//! the same seams an embedder drives: `eval` for inline insertion and
//! `run_pending_scripts_with` for an external source.

use std::error::Error;

use ae_runtime::{ClassicScriptLoad, WindowProxy};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn dynamic_inline_script_runs_once_and_sets_current_script() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r#"
        window.runs = 0;
        window.during = null;
        var dynamic = document.createElement('script');
        dynamic.text = "window.during = document.currentScript; window.runs += 1;";
        document.body.appendChild(dynamic);
        "#,
    )?;
    assert_eq!(window.eval("window.during === dynamic")?.value, "true");
    assert_eq!(
        window.eval("document.currentScript === null")?.value,
        "true"
    );
    assert_eq!(window.eval("window.runs")?.value, "1");
    // Re-connecting an already started element does not evaluate it again.
    window.eval("document.documentElement.appendChild(dynamic)")?;
    assert_eq!(window.eval("window.runs")?.value, "1");
    Ok(())
}

#[test]
fn dynamic_external_script_runs_once_when_moved() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "window.runs = 0;\
         var external = document.createElement('script');\
         external.src = 'once.js';\
         document.body.appendChild(external);",
    )?;
    // No loader was supplied yet, so the element is queued, not started.
    assert_eq!(window.run_pending_scripts()?.executed, 0);
    let first = window.run_pending_scripts_with(|src| {
        assert_eq!(src, "once.js");
        ClassicScriptLoad::Source("window.runs += 1".to_owned())
    })?;
    assert_eq!(first.executed, 1);
    assert_eq!(window.eval("window.runs")?.value, "1");
    window.eval("document.documentElement.appendChild(external)")?;
    let second = window
        .run_pending_scripts_with(|_| ClassicScriptLoad::Source("window.runs += 10".to_owned()))?;
    assert_eq!(second.executed, 0);
    assert_eq!(window.eval("window.runs")?.value, "1");
    Ok(())
}
