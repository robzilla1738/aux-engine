//! Verifies that web pages only expose globals from the pinned WebIDL/ECMA-262
//! allowlist and have no leaked test/host internals (`$262`, `__aeClassicScriptStack`,
//! `__aeSetPointer`, `\0nav.*`), while exposing the required basic `Window` members.

use std::collections::BTreeSet;

use ae_runtime::WindowProxy;

fn allowlist() -> BTreeSet<&'static str> {
    include_str!("window_globals_allowlist.txt")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn new_page() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

#[test]
fn page_exposes_only_allowlisted_globals_and_no_internals() -> TestResult {
    let mut window = new_page()?;
    let allowed = allowlist();
    let raw = window
        .eval(
            "(() => {
                const names = Object.getOwnPropertyNames(globalThis);
                return JSON.stringify(names);
            })()",
        )?
        .value;
    let stripped = raw.trim().trim_start_matches('[').trim_end_matches(']');
    let mut unexpected = Vec::new();
    for entry in stripped.split(',') {
        let name = entry.trim().trim_matches('"');
        if name.is_empty() {
            continue;
        }
        if !allowed.contains(name) {
            unexpected.push(name.to_owned());
        }
    }
    assert!(
        unexpected.is_empty(),
        "unexpected non-WebIDL globals exposed to page: {unexpected:?}"
    );
    let internals = window
        .eval(
            r#"JSON.stringify([
                typeof globalThis.$262,
                typeof globalThis.__aeClassicScriptStack,
                typeof globalThis.__aeSetPointer,
                "$262" in globalThis,
                "__aeClassicScriptStack" in globalThis,
                "__aeSetPointer" in globalThis,
            ])"#,
        )?
        .value;
    assert_eq!(
        internals,
        r#"["undefined","undefined","undefined",false,false,false]"#
    );
    Ok(())
}

#[test]
fn navigator_exposes_no_internal_nav_keys() -> TestResult {
    let mut window = new_page()?;
    let leaked = window
        .eval(
            r#"Object.getOwnPropertyNames(navigator)
                .filter(k => k.startsWith("nav.") || k.startsWith("\0"))
                .join(",")"#,
        )?
        .value;
    assert_eq!(leaked, "", "navigator leaked internal keys: {leaked}");
    let smoke = window
        .eval(
            r#"JSON.stringify((() => {
                let brandError = false;
                try {
                    Object.getOwnPropertyDescriptor(Navigator.prototype, "language").get.call({});
                } catch (e) {
                    brandError = e instanceof TypeError;
                }
                navigator.registerProtocolHandler("web+aux", "https://example.test/?q=%s", "Aux");
                navigator.unregisterProtocolHandler("web+aux", "https://example.test/?q=%s");
                return {
                    langs: navigator.languages.join(","),
                    plugins: navigator.plugins.length,
                    mimeTypes: navigator.mimeTypes.length,
                    active: typeof navigator.userActivation.isActive,
                    brandError,
                };
            })())"#,
        )?
        .value;
    assert!(smoke.contains(r#""langs":"en-US,en""#), "{smoke}");
    assert!(smoke.contains(r#""plugins":0"#), "{smoke}");
    assert!(smoke.contains(r#""mimeTypes":0"#), "{smoke}");
    assert!(smoke.contains(r#""active":"boolean""#), "{smoke}");
    assert!(smoke.contains(r#""brandError":true"#), "{smoke}");
    Ok(())
}

#[test]
fn window_exposes_missing_basics() -> TestResult {
    let mut window = new_page()?;
    let report = window
        .eval(
            "JSON.stringify((() => {
                let moveWrongThis = false;
                try { moveTo.call({}); } catch (e) { moveWrongThis = e instanceof TypeError; }
                const moveToRet = moveTo(10, 20);
                const resizeToRet = resizeTo(800, 600);
                const out = {
                    originType: typeof origin,
                    isSecureContextType: typeof isSecureContext,
                    crossOriginIsolatedType: typeof crossOriginIsolated,
                    outerWidthType: typeof outerWidth,
                    outerHeightType: typeof outerHeight,
                    screenX: screenX,
                    screenY: screenY,
                    moveToType: typeof moveTo,
                    resizeToType: typeof resizeTo,
                    moveToUndefined: moveToRet === undefined,
                    resizeToUndefined: resizeToRet === undefined,
                    moveWrongThis,
                };
                window.outerWidth = 123;
                window.screenX = 45;
                out.outerWidthReplaced = outerWidth === 123;
                out.screenXReplaced = screenX === 45;
                return out;
            })())",
        )?
        .value;
    assert!(report.contains(r#""originType":"string""#), "{report}");
    assert!(
        report.contains(r#""isSecureContextType":"boolean""#),
        "{report}"
    );
    assert!(
        report.contains(r#""crossOriginIsolatedType":"boolean""#),
        "{report}"
    );
    assert!(report.contains(r#""outerWidthType":"number""#), "{report}");
    assert!(report.contains(r#""outerHeightType":"number""#), "{report}");
    assert!(report.contains(r#""screenX":0"#), "{report}");
    assert!(report.contains(r#""screenY":0"#), "{report}");
    assert!(report.contains(r#""moveToType":"function""#), "{report}");
    assert!(report.contains(r#""resizeToType":"function""#), "{report}");
    assert!(report.contains(r#""moveToUndefined":true"#), "{report}");
    assert!(report.contains(r#""resizeToUndefined":true"#), "{report}");
    assert!(report.contains(r#""moveWrongThis":true"#), "{report}");
    assert!(report.contains(r#""outerWidthReplaced":true"#), "{report}");
    assert!(report.contains(r#""screenXReplaced":true"#), "{report}");
    Ok(())
}

#[test]
fn current_script_works_without_window_stack_global() -> TestResult {
    let mut window = new_page()?;
    window.eval(
        r#"
            window.seen = null;
            window.scriptEl = document.createElement("script");
            window.scriptEl.text = "window.seen = document.currentScript;";
            document.body.appendChild(window.scriptEl);
            "#,
    )?;
    let result = window
        .eval(
            r#"JSON.stringify({
                same: window.seen === window.scriptEl,
                afterNull: document.currentScript === null,
                noStack: !("__aeClassicScriptStack" in window),
            })"#,
        )?
        .value;
    assert_eq!(result, r#"{"same":true,"afterNull":true,"noStack":true}"#);
    Ok(())
}
