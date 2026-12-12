//! Spec: WHATWG HTML §4.10.5, §4.10.11, CSS Pseudo-Elements 4 §4.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn pixels(body: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let page = render_html(
        &format!("<!doctype html><body>{body}"),
        &RenderOptions::new(520.0),
    )?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.diagnostics.text_fragments_without_style, 0);
    assert!(page.diagnostics.glyph_runs > 0);
    Ok(page.png)
}

#[test]
fn control_parts_paint_the_slotted_color_and_do_not_ignore_the_selector() -> TestResult {
    for (part, control) in [
        ("placeholder", "<input placeholder=hint>"),
        ("placeholder", "<textarea placeholder=hint></textarea>"),
        ("file-selector-button", "<input type=file>"),
    ] {
        let slotted = pixels(&format!(
            "<div><template shadowrootmode=closed><style>::slotted(*)::{part} {{ color:green }}</style><slot></slot></template>{control}</div>"
        ))?;
        let reference = pixels(&format!(
            "<style>::{part} {{ color:green }}</style><div>{control}</div>"
        ))?;
        let wrong = pixels(&format!(
            "<style>::{part} {{ color:red }}</style><div>{control}</div>"
        ))?;
        assert!(slotted == reference, "wrong style for {control}");
        assert!(slotted != wrong, "no visible color change for {control}");
    }
    Ok(())
}

#[test]
fn editing_replaces_the_hint_and_updates_placeholder_shown() -> TestResult {
    let css = "<style>:placeholder-shown { background-color: pink } ::placeholder { color: green }</style>";
    for (initial, populated, cleared) in [
        (
            "<input id=field placeholder=hint>",
            "<input value=live placeholder=hint>",
            "<input id=field value=old placeholder=hint>",
        ),
        (
            "<textarea id=field placeholder=hint></textarea>",
            "<textarea placeholder=hint>live</textarea>",
            "<textarea id=field placeholder=hint>old</textarea>",
        ),
    ] {
        let hint = pixels(&format!("{css}{initial}"))?;
        let reference = pixels(&format!(
            "<style>input, textarea {{ background-color:pink }} ::placeholder {{ color:green }}</style>{initial}"
        ))?;
        assert_eq!(
            hint, reference,
            "empty control should match :placeholder-shown"
        );
        let edited = pixels(&format!(
            "{css}{initial}<script>field.value='live'</script>"
        ))?;
        let reset = pixels(&format!("{css}{cleared}<script>field.value=''</script>"))?;
        assert_ne!(hint, edited);
        assert_eq!(edited, pixels(populated)?);
        assert_eq!(reset, hint);
    }
    Ok(())
}
