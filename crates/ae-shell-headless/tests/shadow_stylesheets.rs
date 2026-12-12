//! CSSOM §6.2. Style sheet association and disabled flags across tree scopes.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn compare(markup: &str, reference: &str) -> TestResult {
    let render = |body: &str| {
        render_html(
            &format!("<!doctype html><body style='margin:0'>{body}"),
            &RenderOptions::new(96.0),
        )
    };
    let actual = render(markup)?;
    assert_eq!(actual.diagnostics.script_errors, 0);
    assert!(
        actual.png == render(reference)?.png,
        "render differs from reference"
    );
    Ok(())
}

#[test]
fn live_sheet_list_tracks_owners_and_disabling_preserves_indices() -> TestResult {
    compare(
        r#"<style>div { background: red }</style><div id="host"></div>
        <script>
        const root = document.getElementById("host").attachShadow({ mode: "closed" });
        const sheets = root.styleSheets;
        if (sheets !== root.styleSheets || !(sheets instanceof StyleSheetList) || sheets.length) throw 1;
        root.innerHTML = '<style>div { height: 25px; background: green }</style><style type="text/plain">div { background: blue }</style><style>div { background: red }</style><div></div>';
        if (document.styleSheets.length !== 1 || sheets.length !== 2) throw 2;
        const sheet = sheets[1];
        if (!(sheet instanceof CSSStyleSheet) || !(sheet instanceof StyleSheet)) throw 3;
        if (sheet.disabled || sheet.ownerNode.sheet !== sheet || sheets.item(1) !== sheet) throw 4;
        if (sheets.item(2) !== null || sheets[2] !== undefined) throw 5;
        sheet.disabled = 1;
        if (!sheet.disabled || sheets.length !== 2 || sheets[1] !== sheet) throw 6;
        if (document.styleSheets[0].disabled || sheets[0].disabled) throw 7;
        const extra = document.createElement('style');
        if (extra.sheet !== null) throw 8;
        root.appendChild(extra);
        if (sheets.length !== 3 || extra.sheet !== sheets[2]) throw 9;
        root.removeChild(extra);
        if (sheets.length !== 2 || extra.sheet !== null) throw 10;
        </script>"#,
        "<div style='height:25px;background:green'></div>",
    )
}

#[test]
fn declarative_shadow_sheet_can_be_reenabled_without_affecting_document_sheets() -> TestResult {
    compare(
        r#"<style>aside { height: 40px; background:red }</style>
        <div id="host"><template shadowrootmode="open"><style>:host { height: 23px; background: green }</style></template></div>
        <aside></aside>
        <script>
        const root = document.getElementById("host").shadowRoot;
        const sheet = root.styleSheets[0];
        sheet.disabled = true;
        document.styleSheets[0].disabled = true;
        sheet.disabled = false;
        if (sheet.disabled || !document.styleSheets[0].disabled) throw 1;
        </script>"#,
        "<div style='height:23px;background:green'></div>",
    )
}

#[test]
fn changing_slot_name_redistributes_light_children() -> TestResult {
    compare(
        r#"<div id="host"><template shadowrootmode=open><slot></slot><slot></slot></template>
        <div style="height:10px;background:green"></div><div slot=side style="height:15px;background:green"></div></div>
        <script>
        const slots = document.getElementById('host').shadowRoot.querySelectorAll('slot');
        if (slots[1].name !== '') throw 1;
        slots[1].name = 'side';
        if (slots[1].getAttribute('name') !== 'side') throw 2;
        </script>"#,
        "<div style='height:25px;background:green'></div>",
    )
}
