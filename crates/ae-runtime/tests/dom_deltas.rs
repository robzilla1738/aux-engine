//! End-to-end checks that JS DOM and CSSOM mutations emit typed [`DomDelta`]s
//! through [`WindowProxy::take_dom_deltas`] with exact old values.

use ae_dom::DomDelta;
use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn js_dom_and_cssom_mutations_emit_typed_deltas_with_old_values() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    // Discard initial bootstrap deltas from `<html/>` / `<body/>`.
    let _ = window.take_dom_deltas();

    window.eval(
        r#"
        const el = document.createElement("div");
        el.setAttribute("class", "a");
        el.setAttribute("class", "b");
        el.setAttribute("id", "hero");
        el.removeAttribute("class");
        const t = document.createTextNode("hi");
        el.appendChild(t);
        document.body.appendChild(el);
        t.replaceData(0, 2, "bye");
        const detached = document.createElement("span");
        window.__detached = detached;
        "#,
    )?;

    let deltas = window.take_dom_deltas();
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::AttributeChanged {
                namespace: None,
                local_name,
                old_value: Some(old),
                new_value: Some(new),
                ..
            } if local_name == "class" && old == "a" && new == "b"
        )),
        "expected class update delta: {deltas:?}"
    );
    assert!(
        deltas.iter().any(DomDelta::is_id_change),
        "expected id attribute delta: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::AttributeChanged {
                namespace: None,
                local_name,
                old_value: Some(old),
                new_value: None,
                ..
            } if local_name == "class" && old == "b"
        )),
        "expected class removal delta: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::CharacterDataChanged {
                old_value,
                new_value,
                ..
            } if old_value == "hi" && new_value == "bye"
        )),
        "expected character data delta: {deltas:?}"
    );
    assert!(
        deltas
            .iter()
            .any(|d| matches!(d, DomDelta::ChildInserted { .. })),
        "expected child insertion delta: {deltas:?}"
    );
    assert_eq!(window.pending_dom_deltas(), 0);
    Ok(())
}

#[test]
fn detached_node_creation_and_attribute_classification() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let _ = window.take_dom_deltas();
    window.eval("window.__tmp = document.createElement('div');")?;
    assert_eq!(window.pending_dom_deltas(), 1);
    let deltas = window.take_dom_deltas();
    assert!(matches!(deltas.as_slice(), [DomDelta::NodeCreated { .. }]));
    assert!(!deltas[0].invalidates_layout());
    assert!(!deltas[0].invalidates_base_href());

    window.eval(
        "window.__tmp.setAttribute('class', 'x');\
         window.__tmp.setAttribute('href', 'https://example.test/');",
    )?;
    let attr_deltas = window.take_dom_deltas();
    assert!(
        attr_deltas
            .iter()
            .any(|d| d.is_class_change() && !d.invalidates_base_href())
    );
    assert!(attr_deltas.iter().any(DomDelta::invalidates_base_href));
    Ok(())
}

#[test]
fn adopted_style_sheets_emit_typed_delta() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let _ = window.take_dom_deltas();
    window.eval(
        "const s = new CSSStyleSheet();\
         s.replaceSync('div { color: red; }');\
         document.adoptedStyleSheets = [s];\
         document.adoptedStyleSheets = [];",
    )?;
    let deltas = window.take_dom_deltas();
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::AdoptedSheetsChanged {
                shadow_host: None,
                old_count: 0,
                new_count: 1,
            }
        )),
        "expected adoptedStyleSheets 0 -> 1 delta: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|d| matches!(
            d,
            DomDelta::AdoptedSheetsChanged {
                shadow_host: None,
                old_count: 1,
                new_count: 0,
            }
        )),
        "expected adoptedStyleSheets 1 -> 0 delta: {deltas:?}"
    );
    Ok(())
}
