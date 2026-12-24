//! Inline SVG script loading and SVG load event ordering.
//!
//! Spec: SVG 2 §15.3 (`SVGScriptElement`), SVG 2 `SVGElement` load event, and
//! WHATWG HTML §13.2.7 document readiness.

use ae_runtime::{ClassicScriptLoad, WindowProxy};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn svg_inline_href_and_xlink_scripts_run_in_tree_order() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html><body><svg width="10" height="10" xmlns:xlink="http://www.w3.org/1999/xlink">
        <script>window.order = ['inline'];</script>
        <script href="href.js"></script>
        <script xlink:href="xlink.js"></script>
        </svg></body>"#,
    )?;
    let mut loaded = Vec::new();
    let report = window.run_classic_scripts_with(|src| {
        loaded.push(src.to_owned());
        match src {
            "href.js" => ClassicScriptLoad::Source("window.order.push('href')".to_owned()),
            "xlink.js" => ClassicScriptLoad::Source("window.order.push('xlink')".to_owned()),
            _ => ClassicScriptLoad::Missing,
        }
    })?;
    assert_eq!(loaded, ["href.js", "xlink.js"]);
    assert_eq!(report.executed, 3);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        window.eval("window.order.join(',')")?.value,
        "inline,href,xlink"
    );
    Ok(())
}

#[test]
fn svg_load_fires_after_dom_content_loaded_and_only_for_outermost_svg() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html><body>
        <svg id="outer" width="10" height="10"
          onload="window.order.push('outer'); throw new Error('boom')">
          <svg id="inner" width="5" height="5" onload="window.order.push('inner')"></svg>
        </svg>
        <svg id="second" width="10" height="10" onload="window.order.push('second')"></svg>
        </body>"#,
    )?;
    window.eval(
        "window.order = [];
         document.addEventListener('DOMContentLoaded', function () { window.order.push('dcl'); });
         window.addEventListener('load', function () { window.order.push('window-load'); });",
    )?;
    window.fire_trusted_dom_content_loaded_and_load()?;
    assert_eq!(
        window.eval("window.order.join(',')")?.value,
        "dcl,outer,second,window-load"
    );
    Ok(())
}

#[test]
fn svg_load_listener_error_is_reported_after_remaining_load_events() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(
        r#"<!doctype html><body>
        <svg id="outer" width="10" height="10"></svg>
        <svg id="second" width="10" height="10"></svg>
        </body>"#,
    )?;
    window.eval(
        "window.order = [];
         document.getElementById('outer').onload = function () {
           window.order.push('outer');
           throw new Error('boom');
         };
         document.getElementById('second').addEventListener('load', function () {
           window.order.push('second');
         });
         window.addEventListener('load', function () { window.order.push('window-load'); });",
    )?;
    assert!(
        window.fire_trusted_dom_content_loaded_and_load().is_err(),
        "a throwing script-assigned SVG onload handler must be reported"
    );
    assert_eq!(
        window.eval("window.order.join(',')")?.value,
        "outer,second,window-load"
    );
    Ok(())
}
