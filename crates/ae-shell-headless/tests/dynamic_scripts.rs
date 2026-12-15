//! Dynamic classic script insertion and `defer`/`async` ordering through the
//! offline renderer.
//!
//! Spec: WHATWG HTML §4.12.1 (prepare the script element) and §8.1.7.3 (load
//! ordering). External sources come from `tests/pages`; nothing uses a network.

use std::path::PathBuf;

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn pages() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/pages")
}

/// `document.createElement('script')` plus `text` plus `appendChild` runs the
/// inline script, and `document.currentScript` is the element during it.
#[test]
fn dynamically_inserted_inline_script_runs() -> TestResult {
    let page = render_html(
        r#"<!doctype html><body style="margin:0">
        <script>
          var dynamic = document.createElement('script');
          dynamic.text = "window.__dynamicInline = document.currentScript === dynamic;";
          document.body.appendChild(dynamic);
        </script>
        <script>
          if (!window.__dynamicInline) throw new Error('dynamic inline did not run');
          window.onload = function () {
            if (document.currentScript !== null) throw new Error('currentScript leaked');
          };
        </script>
        </body>"#,
        &RenderOptions::new(96.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    // The parser-inserted script, its dynamic inline child, and the check.
    assert_eq!(page.diagnostics.scripts_executed, 3);
    Ok(())
}

/// External `defer` scripts run in document order before `window.onload`, and a
/// dynamically connected external script is prepared through the page loader.
#[test]
fn deferred_scripts_keep_document_order_and_dynamic_src_loads() -> TestResult {
    let mut options = RenderOptions::new(96.0);
    options.document_dir = Some(pages());
    let page = render_html(
        r#"<!doctype html><html><head><meta charset="utf-8">
        <script>window.deferOrder = [];</script>
        <script defer src="script-defer-a.js"></script>
        <script defer src="script-defer-b.js"></script>
        <script>
          var dynamic = document.createElement('script');
          dynamic.src = 'script-dynamic.js';
          document.head.appendChild(dynamic);
        </script>
        <script>
          window.onload = function () {
            if (window.deferOrder.join(',') !== 'a,b') {
              throw new Error('defer order: ' + window.deferOrder.join(','));
            }
            if (!window.dynamicRan) throw new Error('dynamic external did not run');
          };
        </script>
        </head><body style="margin:0">x</body></html>"#,
        &options,
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    // The init script, both deferred scripts, the connecting script, the
    // `onload` installer, and the dynamic external source.
    assert_eq!(page.diagnostics.scripts_executed, 6);
    Ok(())
}

/// A module script executes after classic scripts, never before or as a classic script.
#[test]
fn module_scripts_are_not_run_as_classic() -> TestResult {
    let page = render_html(
        r#"<!doctype html><body style="margin:0">
        <script type="module">window.__moduleRan = true;</script>
        <script>
          if (window.__moduleRan) throw new Error('module ran as classic');
        </script>
        </body>"#,
        &RenderOptions::new(96.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.diagnostics.scripts_executed, 2);
    Ok(())
}
