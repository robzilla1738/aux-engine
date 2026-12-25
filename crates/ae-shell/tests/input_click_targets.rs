#![forbid(unsafe_code)]

//! INPUT-01: what a trusted pointer or key gesture reaches, driven through the
//! shell and the sandboxed renderer.
//!
//! Spec: UI Events §5.3 and Pointer Events 3 §11 (the click target is the
//! nearest common inclusive ancestor of the press and release targets),
//! WHATWG HTML §6.5 (activation behaviour), §4.10.18.5 (disabled controls),
//! §6.6.6 (`activeElement`).

use std::time::{Duration, Instant};

use ae_embed::sdk::HostSurface;
use ae_shell::{ClickNavigation, ClickOutcome, InteractiveBrowser, ProcessLauncher};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn launcher() -> ProcessLauncher {
    let renderer = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(std::path::Path::parent)
                .map(|debug| debug.join("ae-renderer"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("target/debug/ae-renderer"));
    ProcessLauncher::SandboxedRenderer(renderer)
}

/// Every element row is 40px tall with a 10px gap, so row `i` is centred at
/// `y = 50 * i + 20`. `LOG` records `type@target-id` for every event below.
const HEAD: &str = r"<!doctype html><html><head><style>
button,input,textarea,a,.row{display:block;width:200px;height:40px;margin:0 0 10px 0;padding:0;border:0;overflow:hidden}
</style><script>
window.L=[];
function name(t){return t===document?'#doc':t===window?'#win':(t&&t.id)||(t&&t.nodeName)||'?';}
['pointerdown','mousedown','pointerup','mouseup','click','auxclick','keydown','beforeinput','input','change']
.forEach(function(k){window.addEventListener(k,function(e){L.push(k+'@'+name(e.target));},true);});
</script></head><body style='margin:0'>";

fn open(body: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    Ok(InteractiveBrowser::open(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.test/start",
        &format!("{HEAD}{body}</body></html>"),
    )?)
}

fn row(i: u16) -> f32 {
    f32::from(i) * 50.0 + 20.0
}

fn gesture(
    browser: &mut InteractiveBrowser,
    press: u16,
    release: u16,
) -> Result<ClickOutcome, Box<dyn std::error::Error>> {
    let _ = browser.pointer_down(50.0, row(press), 1)?;
    Ok(browser.pointer_up(50.0, row(release))?)
}

fn eval(
    browser: &mut InteractiveBrowser,
    script: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let frame = browser.root_frame();
    Ok(browser.evaluate_in_frame(frame, script)?)
}

/// Drains the event log as one space-separated string.
fn log(browser: &mut InteractiveBrowser) -> Result<String, Box<dyn std::error::Error>> {
    eval(browser, "var out=L.join(' ');L=[];out")
}

/// Waits for every submitted input request to be answered.
fn settle(browser: &mut InteractiveBrowser) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let done = browser.poll_requests(Instant::now());
        if !done.is_empty() {
            for request in done {
                let _ = request.result?;
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err("input request was not answered".into())
}

fn press_key(browser: &mut InteractiveBrowser, key: &str, text: &str) -> TestResult {
    let frame = browser.root_frame();
    let _ = browser.submit_key(frame, ae_kernel::KeyKind::Down, key, key, text, 0, false)?;
    settle(browser)
}

#[test]
fn release_away_from_the_press_clicks_their_common_ancestor_only() -> TestResult {
    let mut browser = open(
        "<div id=box><button id=a>a</button><button id=z>z</button></div>\
         <a id=l href=/link>link</a><button id=y>y</button>\
         <form action=/sent><button id=s>send</button></form>",
    )?;

    let outcome = gesture(&mut browser, 0, 1)?;
    assert_eq!(outcome.navigation, None);
    let seen = log(&mut browser)?;
    assert!(seen.contains("mousedown@a"), "{seen}");
    assert!(seen.contains("mouseup@z"), "{seen}");
    assert!(seen.ends_with("click@box"), "{seen}");

    // Dragging off a link must not follow it.
    let outcome = gesture(&mut browser, 2, 3)?;
    assert_eq!(outcome.navigation, None);
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@BODY"), "{seen}");

    // Releasing over a submit button that was never pressed submits nothing.
    let outcome = gesture(&mut browser, 3, 4)?;
    assert_eq!(outcome.navigation, None);

    // The same elements still work when pressed and released on them.
    let outcome = gesture(&mut browser, 2, 2)?;
    assert_eq!(
        outcome.navigation,
        Some(ClickNavigation::Load(
            "https://example.test/link".to_owned()
        ))
    );
    let outcome = gesture(&mut browser, 4, 4)?;
    assert!(
        outcome.navigation.is_some(),
        "the pressed submit button submits"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_press_on_a_child_of_a_control_activates_the_control() -> TestResult {
    let mut browser = open(
        "<form action=/sent><button id=s><span id=inside class=row>send</span></button></form>",
    )?;
    let outcome = gesture(&mut browser, 0, 0)?;
    assert!(
        outcome.navigation.is_some(),
        "clicking the label of a submit button submits its form"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_pressed_element_removed_before_release_clicks_its_former_parent() -> TestResult {
    let mut browser = open(
        "<div id=box class=row><button id=a>a</button></div><script>\
         document.getElementById('a').addEventListener('pointerdown',function(){\
         this.remove();});</script>",
    )?;
    let _ = gesture(&mut browser, 0, 0)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@box"), "{seen}");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_canceled_pointerdown_still_clicks() -> TestResult {
    let mut browser = open(
        "<button id=a>a</button><script>document.getElementById('a')\
         .addEventListener('pointerdown',function(e){e.preventDefault()});</script>",
    )?;
    let _ = gesture(&mut browser, 0, 0)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@a"), "{seen}");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn disabled_controls_get_no_click_and_do_not_activate() -> TestResult {
    let mut browser = open(
        "<form action=/a><button id=x disabled>x</button></form>\
         <form action=/b><input id=y type=submit disabled></form>\
         <input id=c type=checkbox disabled>\
         <fieldset disabled style='margin:0;padding:0;border:0;height:50px'>\
         <input id=f type=checkbox></fieldset>\
         <form action=/c><button id=n disabled><span id=in class=row>n</span></button></form>\
         <script>document.getElementById('in').addEventListener('click',function(){\
         window.heard=true;});</script>",
    )?;
    for index in 0..4 {
        let outcome = gesture(&mut browser, index, index)?;
        assert_eq!(outcome.navigation, None, "row {index}");
        assert!(!outcome.activated, "row {index}");
    }
    let seen = log(&mut browser)?;
    for blocked in ["mousedown@", "mouseup@", "click@", "change@"] {
        assert!(!seen.contains(blocked), "{blocked} in {seen}");
    }
    for allowed in ["pointerdown@x", "pointerup@c"] {
        assert!(seen.contains(allowed), "missing {allowed} in {seen}");
    }
    assert_eq!(
        eval(
            &mut browser,
            "String(document.getElementById('c').checked)+document.getElementById('f').checked"
        )?,
        "falsefalse"
    );

    // Content of a disabled button still hears the click, the button and
    // everything above it do not, and nothing submits.
    let outcome = gesture(&mut browser, 4, 4)?;
    assert_eq!(outcome.navigation, None);
    assert_eq!(eval(&mut browser, "String(window.heard)")?, "true");
    let seen = log(&mut browser)?;
    assert!(!seen.contains("click@"), "{seen}");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn buttons_bitmask_follows_ui_events_order() -> TestResult {
    let mut browser = open(
        "<button id=a>a</button><script>window.B=[];document.getElementById('a')\
         .addEventListener('pointerdown',function(e){B.push(e.button+'/'+e.buttons)});</script>",
    )?;
    let frame = browser.root_frame();
    for button in [0_u8, 1, 2, 3, 4] {
        for kind in [ae_kernel::PointerKind::Down, ae_kernel::PointerKind::Up] {
            let _ = browser.submit_pointer(frame, kind, 50.0, row(0), 0.0, 0.0, button, 1, 0)?;
            settle(&mut browser)?;
        }
    }
    assert_eq!(eval(&mut browser, "B.join(' ')")?, "0/1 1/4 2/2 3/8 4/16");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn typed_keys_respect_readonly_maxlength_the_caret_and_the_input_type() -> TestResult {
    let mut browser = open(
        "<input id=ro readonly value=keep><input id=m maxlength=2><input id=t value=ac>\
         <input id=c type=checkbox>",
    )?;
    let _ = gesture(&mut browser, 0, 0)?;
    press_key(&mut browser, "x", "x")?;
    press_key(&mut browser, "Backspace", "")?;
    assert_eq!(
        eval(&mut browser, "document.getElementById('ro').value")?,
        "keep"
    );

    let _ = gesture(&mut browser, 1, 1)?;
    for _ in 0..4 {
        press_key(&mut browser, "x", "x")?;
    }
    assert_eq!(
        eval(&mut browser, "document.getElementById('m').value")?,
        "xx"
    );

    let _ = gesture(&mut browser, 2, 2)?;
    let _ = eval(
        &mut browser,
        "document.getElementById('t').setSelectionRange(1,1)",
    )?;
    press_key(&mut browser, "b", "b")?;
    let state = "var t=document.getElementById('t');t.value+':'+t.selectionStart";
    assert_eq!(eval(&mut browser, state)?, "abc:2");
    press_key(&mut browser, "Backspace", "")?;
    assert_eq!(eval(&mut browser, state)?, "ac:1");
    let _ = eval(
        &mut browser,
        "document.getElementById('t').setSelectionRange(0,2)",
    )?;
    press_key(&mut browser, "z", "z")?;
    assert_eq!(eval(&mut browser, state)?, "z:1");

    let _ = gesture(&mut browser, 3, 3)?;
    press_key(&mut browser, "x", "x")?;
    assert_eq!(
        eval(&mut browser, "document.getElementById('c').value")?,
        "on"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn link_addresses_resolve_against_the_base_element() -> TestResult {
    let mut browser = open("<base href='https://other.test/dir/'><a id=a href=page>x</a>")?;
    let hover = browser.pointer_move(50.0, row(0), false)?;
    assert_eq!(
        hover.hovered_link.as_deref(),
        Some("https://other.test/dir/page")
    );
    let outcome = gesture(&mut browser, 0, 0)?;
    assert_eq!(
        outcome.navigation,
        Some(ClickNavigation::Load(
            "https://other.test/dir/page".to_owned()
        ))
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn active_element_is_retargeted_to_the_shadow_host() -> TestResult {
    let mut browser = open(
        "<div id=h class=row></div><script>\
         window.R=document.getElementById('h').attachShadow({mode:'closed'});\
         R.innerHTML='<button id=inner style=\"display:block;width:200px;height:40px\">i</button>';\
         </script>",
    )?;
    let _ = gesture(&mut browser, 0, 0)?;
    let seen = "name(document.activeElement)+' '+name(R.activeElement)";
    assert_eq!(eval(&mut browser, seen)?, "h inner");
    let _ = eval(
        &mut browser,
        "R.getElementById('inner').blur();R.getElementById('inner').focus()",
    )?;
    assert_eq!(eval(&mut browser, seen)?, "h inner");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_moved_focused_element_keeps_focus() -> TestResult {
    let mut browser = open("<div id=from><button id=a>a</button></div><div id=to></div>")?;
    let _ = gesture(&mut browser, 0, 0)?;
    let state = eval(
        &mut browser,
        "var a=document.getElementById('a');a.focus();\
         document.getElementById('to').moveBefore(a,null);name(document.activeElement)",
    )?;
    assert_eq!(state, "a");
    // Removal is still a removal.
    let state = eval(
        &mut browser,
        "a.remove();document.body.append(a);name(document.activeElement)",
    )?;
    assert_eq!(state, "BODY");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn an_inert_dialog_takes_no_focus() -> TestResult {
    let mut browser =
        open("<input id=outer><dialog id=d inert><input id=inner autofocus></dialog>")?;
    let state = eval(
        &mut browser,
        "document.getElementById('outer').focus();document.getElementById('d').show();\
         name(document.activeElement)",
    )?;
    assert_eq!(state, "outer");
    let state = eval(
        &mut browser,
        "document.getElementById('inner').focus();name(document.activeElement)",
    )?;
    assert_eq!(state, "outer");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_disabled_fieldset_stops_script_clicks_from_submitting() -> TestResult {
    let mut browser = open(
        "<form id=f><fieldset disabled><button id=s>s</button></fieldset></form>\
         <script>window.sent=0;document.getElementById('f').addEventListener('submit',\
         function(e){sent+=1;e.preventDefault();});</script>",
    )?;
    let seen = eval(
        &mut browser,
        "var s=document.getElementById('s');s.click();\
         s.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true}));String(sent)",
    )?;
    assert_eq!(seen, "0");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_script_value_write_moves_the_caret_only_when_the_value_changes() -> TestResult {
    let mut browser = open("<input id=t value=hello>")?;
    let script = "var t=document.getElementById('t');t.value='hello';\
         t.setSelectionRange(1,3);t.value='he\\nllo';var kept=t.selectionStart;\
         t.value='other';kept+':'+t.selectionStart";
    assert_eq!(eval(&mut browser, script)?, "1:5");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn a_click_on_inline_content_targets_the_inline_element() -> TestResult {
    let mut browser = open(
        "<p style='margin:0;font:16px/40px sans-serif'><span id=s>word</span> \
         and <a id=l href=/inline style='display:inline;width:auto;height:auto;margin:0'>\
         <em id=e>the link</em></a></p>",
    )?;
    for (id, expected) in [("s", "s"), ("e", "e")] {
        let at = eval(
            &mut browser,
            &format!(
                "var r=document.getElementById('{id}').getBoundingClientRect();\
                 (r.left+r.width/2)+' '+(r.top+r.height/2)"
            ),
        )?;
        let (x, y) = at.split_once(' ').ok_or("no rect")?;
        let (x, y) = (x.parse::<f32>()?, y.parse::<f32>()?);
        let _ = browser.pointer_down(x, y, 1)?;
        let _ = browser.pointer_up(x, y)?;
        let seen = log(&mut browser)?;
        assert!(seen.ends_with(&format!("click@{expected}")), "{id}: {seen}");
    }
    browser.shutdown()?;
    Ok(())
}

#[test]
fn the_topmost_painted_element_takes_the_pointer() -> TestResult {
    let mut browser = open(
        "<div id=bar style='position:fixed;left:0;top:0;width:200px;height:40px;z-index:2'>bar</div>\
         <div id=over style='position:fixed;left:0;top:50px;width:200px;height:40px;z-index:3;\
         pointer-events:none'>over</div>\
         <div id=first class=row>first</div><div id=under class=row>under</div>\
         <div id=third class=row>third</div><div style='height:2000px'></div>",
    )?;
    // The earlier, higher-`z-index` bar beats the later in-flow row.
    let _ = gesture(&mut browser, 0, 0)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@bar"), "{seen}");
    // `pointer-events: none` lets the row below take the pointer.
    let _ = gesture(&mut browser, 1, 1)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@under"), "{seen}");
    // Scrolled by one row: the fixed bar stays, the rows move up.
    browser.scroll_to(0, 50)?;
    let _ = gesture(&mut browser, 0, 0)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@bar"), "{seen}");
    let _ = gesture(&mut browser, 1, 1)?;
    let seen = log(&mut browser)?;
    assert!(seen.ends_with("click@third"), "{seen}");
    browser.shutdown()?;
    Ok(())
}

/// Spec: WHATWG HTML §6.4.2. A trusted press or key activates the window; a
/// script-made event and the Escape key do not.
#[test]
fn a_persons_input_activates_the_window() -> TestResult {
    let state = "navigator.userActivation.hasBeenActive+'/'+navigator.userActivation.isActive";
    let mut browser = open("<button id=a>a</button>")?;
    assert_eq!(eval(&mut browser, state)?, "false/false");
    let _ = eval(&mut browser, "document.getElementById('a').click();1")?;
    press_key(&mut browser, "Escape", "")?;
    assert_eq!(eval(&mut browser, state)?, "false/false");
    let _ = gesture(&mut browser, 0, 0)?;
    assert_eq!(eval(&mut browser, state)?, "true/true");
    browser.shutdown()?;

    let mut browser = open("<input id=t>")?;
    let _ = eval(&mut browser, "document.getElementById('t').focus();1")?;
    assert_eq!(eval(&mut browser, state)?, "false/false");
    press_key(&mut browser, "a", "a")?;
    assert_eq!(eval(&mut browser, state)?, "true/true");
    browser.shutdown()?;
    Ok(())
}

/// A page whose serialization exceeds the old inline answer cap opens, carries
/// the large answer whole, and keeps taking input.
#[test]
fn a_page_of_five_thousand_elements_opens_and_takes_pointer_moves() -> TestResult {
    let mut browser = open(
        "<div id=h></div><script>var d=document.getElementById('h');\
         for(var i=0;i<5000;i++){var e=document.createElement('span');e.textContent='x';\
         d.appendChild(e);}window.moves=0;addEventListener('pointermove',function(){\
         d.firstChild.textContent=++moves;});</script>",
    )?;
    let _ = browser.pointer_move(10.0, 20.0, false)?;
    assert_eq!(eval(&mut browser, "moves")?, "1");
    // A large answer is streamed through the bulk path, not fatal.
    let html = eval(&mut browser, "document.documentElement.outerHTML")?;
    assert!(
        html.len() > 64 * 1024,
        "serialization was cut to {}",
        html.len()
    );
    assert!(html.contains("<span>x</span>"));
    assert_eq!(eval(&mut browser, "moves")?, "1");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn pseudo_element_backdrops_take_the_pointer_for_their_origin() -> TestResult {
    let mut browser = open(
        "<style>#m::before{content:'';position:fixed;left:0;top:0;width:800px;height:600px;background:rgba(0,0,0,.9);z-index:5}         #box{position:fixed;left:300px;top:300px;width:100px;height:100px;z-index:6}</style>         <form action=/delete><button id=del>delete</button></form><input type=checkbox id=c>         <a id=l href=/leave>leave</a><div id=m><div id=box>modal</div></div>",
    )?;
    assert_eq!(
        eval(&mut browser, "document.elementFromPoint(50,20).id")?,
        "m"
    );
    let outcome = gesture(&mut browser, 0, 0)?;
    assert_eq!(outcome.navigation, None);
    let seen = log(&mut browser)?;
    assert!(seen.contains("click@m"), "{seen}");
    assert!(!seen.contains("click@del"), "{seen}");
    assert_eq!(
        eval(&mut browser, "document.getElementById('c').checked")?,
        "false"
    );
    assert_eq!(
        eval(&mut browser, "document.elementFromPoint(350,350).id")?,
        "box"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn javascript_links_run_on_a_trusted_click() -> TestResult {
    let mut browser = open(
        "<a id=v href='javascript:void(0)'>void</a>         <a id=r href='javascript:window.RAN=(window.RAN||0)+1'>run</a>         <a id=o href='javascript:void(0)' onclick='window.OC=1'>oc</a>         <a id=p href='javascript:void(0)' onclick='return false'>p</a>         <a id=sp href='JavaScript:;'><span style='display:block;height:40px'>s</span></a>",
    )?;
    let outcome = gesture(&mut browser, 0, 0)?;
    assert_eq!(outcome.navigation, None);
    assert_eq!(eval(&mut browser, "window.RAN||0")?, "0");
    let outcome = gesture(&mut browser, 1, 1)?;
    assert_eq!(outcome.navigation, None);
    assert_eq!(eval(&mut browser, "window.RAN||0")?, "1");
    let outcome = gesture(&mut browser, 2, 2)?;
    assert_eq!(outcome.navigation, None);
    assert_eq!(eval(&mut browser, "window.OC||0")?, "1");
    let outcome = gesture(&mut browser, 3, 3)?;
    assert_eq!(outcome.navigation, None);
    assert_eq!(eval(&mut browser, "window.RAN||0")?, "1");
    let outcome = gesture(&mut browser, 4, 4)?;
    assert_eq!(outcome.navigation, None);
    browser.shutdown()?;
    Ok(())
}

#[test]
fn prevent_default_on_release_does_not_cancel_activation() -> TestResult {
    for stage in ["pointerup", "mouseup"] {
        let mut browser = open(&format!(
            "<a id=l href=/gone>go</a><form action=/sent><button id=s>send</button></form>             <input id=c type=checkbox><script>addEventListener('{stage}',             function(e){{e.preventDefault();}});</script>"
        ))?;
        let outcome = gesture(&mut browser, 0, 0)?;
        assert_eq!(
            outcome.navigation,
            Some(ClickNavigation::Load(
                "https://example.test/gone".to_owned()
            )),
            "{stage}"
        );
        let _ = log(&mut browser)?;
        let outcome = gesture(&mut browser, 1, 1)?;
        assert!(
            matches!(
                &outcome.navigation,
                Some(ClickNavigation::Load(url))
                    if url.starts_with("https://example.test/sent")
            ),
            "{stage}: {:?}",
            outcome.navigation
        );
        let _ = gesture(&mut browser, 2, 2)?;
        assert_eq!(
            eval(&mut browser, "document.getElementById('c').checked")?,
            "true",
            "{stage}"
        );
        browser.shutdown()?;
    }
    Ok(())
}

#[test]
fn a_button_without_a_form_in_a_link_follows_the_link() -> TestResult {
    let mut browser = open(
        "<a id=l href=/inside style='display:block;width:200px;height:80px'>         <button id=b style='display:block;width:200px;height:80px'>go</button></a>",
    )?;
    let outcome = gesture(&mut browser, 0, 0)?;
    assert_eq!(
        outcome.navigation,
        Some(ClickNavigation::Load(
            "https://example.test/inside".to_owned()
        ))
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn wheel_scroll_keeps_hover_and_click_on_the_same_link() -> TestResult {
    use std::fmt::Write as _;
    let mut body = String::new();
    for index in 0..40 {
        let _ = write!(
            body,
            "<a id=l{index} href=/n{index} style='margin:0'>{index}</a>"
        );
    }
    let mut browser = open(&body)?;
    let frame = browser.root_frame();
    let _ = browser.submit_pointer(
        frame,
        ae_kernel::PointerKind::Wheel,
        300.0,
        300.0,
        0.0,
        400.0,
        0,
        0,
        0,
    )?;
    settle(&mut browser)?;
    let hover = browser.pointer_move(50.0, 10.0, false)?;
    assert_eq!(
        hover.hovered_link.as_deref(),
        Some("https://example.test/n10")
    );
    let _ = browser.pointer_down(50.0, 10.0, 1)?;
    let up = browser.pointer_up(50.0, 10.0)?;
    assert_eq!(
        up.navigation,
        Some(ClickNavigation::Load("https://example.test/n10".to_owned()))
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn returning_false_from_onsubmit_cancels_navigation() -> TestResult {
    let mut browser = open(
        "<form action=/blocked onsubmit='return false'><button id=s>blocked</button></form>\
         <form action=/allowed><button id=t>allowed</button></form>",
    )?;
    let outcome = gesture(&mut browser, 0, 0)?;
    assert_eq!(outcome.navigation, None);
    let outcome = gesture(&mut browser, 1, 1)?;
    assert!(
        matches!(
            &outcome.navigation,
            Some(ClickNavigation::Load(url))
                if url.starts_with("https://example.test/allowed")
        ),
        "{:?}",
        outcome.navigation
    );
    browser.shutdown()?;
    Ok(())
}
