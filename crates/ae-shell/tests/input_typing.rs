#![forbid(unsafe_code)]

//! INPUT-01: what a page sees when a person types, tabs and presses Enter in
//! the shell, through the sandboxed renderer.
//!
//! Spec: UI Events §5 (keyboard and input events), Input Events 2 §4, WHATWG
//! HTML §6.6.3 (sequential navigation) and §4.10.21.2 (implicit submission).

use ae_embed::sdk::HostSurface;
use ae_shell::{InteractiveBrowser, ProcessLauncher};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HEAD: &str = r"<!doctype html><html><head><style>
input,textarea,button,a{display:block;width:200px;height:40px;margin:0 0 10px 0;padding:0;border:0}
</style><script>
window.L=[];
['keydown','keypress','beforeinput','input','keyup','submit'].forEach(function(k){
  addEventListener(k,function(e){
    L.push(k+(e.isTrusted?'':'?')+(e.key?':'+e.key:'')+(e.inputType?':'+e.inputType:''));
  },true);
});
</script></head><body style='margin:0'>";

fn open(body: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    let renderer = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(std::path::Path::parent)
                .map(|debug| debug.join("ae-renderer"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("target/debug/ae-renderer"));
    Ok(InteractiveBrowser::open(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        ProcessLauncher::SandboxedRenderer(renderer),
        "https://example.test/start",
        &format!("{HEAD}{body}</body></html>"),
    )?)
}

fn eval(
    browser: &mut InteractiveBrowser,
    script: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let frame = browser.root_frame();
    Ok(browser.evaluate_in_frame(frame, script)?)
}

fn log(browser: &mut InteractiveBrowser) -> Result<String, Box<dyn std::error::Error>> {
    eval(browser, "var out=L.join(' ');L=[];out")
}

fn click_first(browser: &mut InteractiveBrowser) -> TestResult {
    let _ = browser.pointer_down(50.0, 20.0, 1)?;
    let _ = browser.pointer_up(50.0, 20.0)?;
    let _ = log(browser)?;
    Ok(())
}

#[test]
fn typing_fires_trusted_keydown_beforeinput_and_input() -> TestResult {
    let mut browser = open("<input id=t>")?;
    click_first(&mut browser)?;
    assert_eq!(browser.type_into_focused("ab")?, "ab");
    assert_eq!(
        log(&mut browser)?,
        "keydown:a keypress:a beforeinput:insertText input:insertText keyup:a \
         keydown:b keypress:b beforeinput:insertText input:insertText keyup:b"
    );
    let _ = browser.backspace_in_focused()?;
    assert_eq!(
        log(&mut browser)?,
        "keydown:Backspace beforeinput:deleteContentBackward input:deleteContentBackward \
         keyup:Backspace"
    );
    assert_eq!(
        eval(&mut browser, "document.getElementById('t').value")?,
        "a"
    );
    let _ = browser.paste_into_focused("pasted")?;
    assert_eq!(
        log(&mut browser)?,
        "keydown:v beforeinput:insertFromPaste input:insertFromPaste keyup:v"
    );
    assert_eq!(
        eval(&mut browser, "document.getElementById('t').value")?,
        "apasted"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn prevent_default_stops_typing_at_every_stage() -> TestResult {
    for stage in ["keydown", "keypress", "beforeinput"] {
        let mut browser = open(&format!(
            "<input id=t value=v><script>addEventListener('{stage}',\
             function(e){{e.preventDefault();}});</script>"
        ))?;
        click_first(&mut browser)?;
        assert_eq!(browser.type_into_focused("x")?, "v", "{stage}");
        let seen = log(&mut browser)?;
        assert!(!seen.contains(" input:"), "{stage}: {seen}");
        browser.shutdown()?;
    }
    Ok(())
}

#[test]
fn a_textarea_takes_a_line_break_from_enter() -> TestResult {
    let mut browser = open("<textarea id=t></textarea>")?;
    click_first(&mut browser)?;
    let _ = browser.type_into_focused("a\nb")?;
    assert_eq!(
        eval(
            &mut browser,
            "JSON.stringify(document.getElementById('t').value)"
        )?,
        "\"a\\nb\""
    );
    assert!(log(&mut browser)?.contains("beforeinput:insertLineBreak"));
    browser.shutdown()?;
    Ok(())
}

#[test]
fn tab_fires_keydown_and_follows_tab_index_unless_canceled() -> TestResult {
    let mut browser =
        open("<input id=a><input id=skip tabindex=-1><input id=b><input id=first tabindex=1>")?;
    let mut order = Vec::new();
    for _ in 0..3 {
        let (_, id) = browser.tab_next()?;
        order.push(id.unwrap_or_default());
    }
    assert_eq!(order, ["first", "a", "b"]);
    let seen = log(&mut browser)?;
    assert!(seen.starts_with("keydown:Tab"), "{seen}");
    let _ = eval(
        &mut browser,
        "addEventListener('keydown',function(e){if(e.key==='Tab')e.preventDefault();});1",
    )?;
    let _ = browser.tab_next()?;
    assert_eq!(eval(&mut browser, "document.activeElement.id")?, "b");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn enter_submits_a_form_unless_canceled() -> TestResult {
    let mut browser = open(
        "<form action='/go'><input id=t name=q value=1></form>\
         <script>var cancel=true;addEventListener('keydown',\
         function(e){if(cancel&&e.key==='Enter')e.preventDefault();});</script>",
    )?;
    click_first(&mut browser)?;
    assert_eq!(browser.activate_focused_with_key(true)?, None);
    assert!(!log(&mut browser)?.contains("submit"));
    let _ = eval(&mut browser, "cancel=false;1")?;
    let navigation = browser.activate_focused_with_key(true)?;
    assert!(
        navigation.is_some(),
        "Enter in a text field submits its form"
    );
    assert!(log(&mut browser)?.contains("submit"));
    browser.shutdown()?;
    Ok(())
}

#[test]
fn shell_typing_respects_readonly_maxlength_and_caret() -> TestResult {
    let mut browser =
        open("<input id=r readonly value=ro><input id=m maxlength=2><input id=c value=abc>")?;
    let click_row = |browser: &mut InteractiveBrowser, row: f32| -> TestResult {
        let y = row * 50.0 + 20.0;
        let _ = browser.pointer_down(50.0, y, 1)?;
        let _ = browser.pointer_up(50.0, y)?;
        let _ = log(browser)?;
        Ok(())
    };
    click_row(&mut browser, 0.0)?;
    let _ = browser.type_into_focused("xy")?;
    assert_eq!(
        eval(&mut browser, "document.getElementById('r').value")?,
        "ro"
    );
    click_row(&mut browser, 1.0)?;
    let _ = browser.type_into_focused("abcd")?;
    assert_eq!(
        eval(&mut browser, "document.getElementById('m').value")?,
        "ab"
    );
    click_row(&mut browser, 2.0)?;
    let _ = eval(
        &mut browser,
        "var c=document.getElementById('c'); c.focus(); c.setSelectionRange(1,1); 1",
    )?;
    let _ = browser.type_into_focused("Z")?;
    assert_eq!(
        eval(&mut browser, "document.getElementById('c').value")?,
        "aZbc"
    );
    browser.shutdown()?;
    Ok(())
}
