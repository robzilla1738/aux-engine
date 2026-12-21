//! Child-authoritative host behavior over typed IPC v5.
//!
//! Each test mutates only the sandboxed child document through
//! `evaluate_in_frame` and then asserts that the host answers/acts from the
//! child's live document, never from the stale host shadow copy.

use ae_embed::sdk::HostSurface;
use ae_shell::{ClickNavigation, InteractiveBrowser, ProcessLauncher};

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

fn open(url: &str, html: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    Ok(InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 320,
        },
        launcher(),
        url,
        html,
    )?)
}

#[test]
fn child_only_focus_value_and_selection_win_over_the_shadow() -> TestResult {
    let html = r#"<!doctype html><html><body style="margin:0;font-size:16px">
      <input id="q" type="text" value="shadow">
      <input id="pw" type="password">
      <p id="p">shadow words</p>
    </body></html>"#;
    let mut browser = open("https://child.test/page", html)?;
    let root = browser.root_frame();

    // Mutate the value and focus only inside the child. The shadow input still
    // holds "shadow" and has no focus.
    browser.evaluate_in_frame(
        root,
        "(function(){var q=document.getElementById('q');q.value='child';q.focus();\
         document.getElementById('p').textContent='child words';return 'ok';})()",
    )?;
    let shadow_value = browser.with_root_document(|doc| {
        let slot = doc
            .get_element_by_id("q")
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "shadow input missing".to_owned())?;
        doc.attribute(slot, "value")
            .map(|value| value.unwrap_or_default().to_owned())
            .map_err(|err| err.to_string())
    })??;
    assert_eq!(shadow_value, "shadow", "shadow must stay stale");

    assert_eq!(browser.focused_dom_id()?.as_deref(), Some("q"));
    assert_eq!(
        browser.focused_control_value()?.as_deref(),
        Some("child"),
        "focused value must come from the child"
    );
    assert!(browser.is_focused_text_entry());
    assert!(!browser.is_focused_secure_field());

    // Editing goes to the child's value even though the shadow says "shadow".
    assert_eq!(browser.type_into_focused("!")?, "child!");
    assert_eq!(browser.focused_control_value()?.as_deref(), Some("child!"));
    assert_eq!(
        browser.evaluate_in_frame(root, "document.getElementById('q').value")?,
        "child!"
    );

    // A child-only password focus blocks clipboard copy.
    browser.evaluate_in_frame(root, "document.getElementById('pw').focus(); 'ok'")?;
    assert!(browser.is_focused_secure_field());
    let blocked = browser.copy_root_selection_or_control_checked()?;
    assert!(
        blocked.blocked_secure,
        "child password focus must block copy"
    );
    browser.evaluate_in_frame(root, "document.getElementById('q').focus(); 'ok'")?;
    assert!(browser.select_all_in_root()?);
    let copied = browser.copy_root_selection_or_control_checked()?;
    assert!(!copied.blocked_secure);
    assert_eq!(copied.text, "child!");

    // Selection + highlight count come from the child text node.
    let selection = browser.select_and_copy_text(root, "p", 0, 5)?;
    assert_eq!(selection.selected_text, "child");
    assert_eq!(selection.copied_text, "child");
    assert!(selection.highlighted_fragments > 0);
    assert!(
        browser.frame_raster(root)?.selected_fragments > 0,
        "child selection must be reflected in the raster receipt"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn child_only_form_activation_and_focus_stops_win_over_the_shadow() -> TestResult {
    let html = r#"<!doctype html><html><body style="margin:0">
      <form id="form" action="https://forms.test/shadow" method="get">
        <input id="q" name="q" value="shadow">
        <button id="go" type="submit" style="display:block;width:160px;height:30px">Go</button>
      </form>
    </body></html>"#;
    let mut browser = open("https://form.test/page", html)?;
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        "(function(){var f=document.getElementById('form');\
         f.setAttribute('action','https://forms.test/child');\
         document.getElementById('q').value='live';\
         var b=document.createElement('button');b.id='added';b.type='button';\
         b.textContent='Added';b.style.display='block';b.style.width='80px';b.style.height='24px';\
         document.getElementById('form').appendChild(b);return 'ok';})()",
    )?;
    let go_point = browser.evaluate_in_frame(
        root,
        "(function(){var r=document.getElementById('go').getBoundingClientRect();\
         return ((r.left+r.width/2)+'\\t'+(r.top+r.height/2));})()",
    )?;
    let mut go_fields = go_point.split('\t');
    let gx: f32 = go_fields.next().unwrap_or("0").parse()?;
    let gy: f32 = go_fields.next().unwrap_or("0").parse()?;
    let outcome = browser.click_at(gx, gy)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("go"));
    let Some(ClickNavigation::Load(url)) = outcome.navigation else {
        return Err("child form activation produced no navigation".into());
    };
    assert!(
        url.starts_with("https://forms.test/child?"),
        "child action must win over shadow: {url}"
    );
    assert!(
        url.contains("q=live"),
        "child value must be submitted: {url}"
    );
    assert!(
        !url.contains("shadow"),
        "stale shadow action/value leaked: {url}"
    );

    // A focus stop inserted only in the child participates in the Tab ring.
    let mut ring = Vec::new();
    for _ in 0..4 {
        let (_, id) = browser.tab_next()?;
        ring.push(id.unwrap_or_default());
    }
    assert!(
        ring.iter().any(|id| id == "added"),
        "child-added button missing from focus ring: {ring:?}"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn child_only_hit_hover_link_and_drag_selection_win_over_the_shadow() -> TestResult {
    let html = r#"<!doctype html><html><body style="margin:0;padding:0;font-size:16px">
      <p id="a" style="margin:0;height:24px">shadow alpha</p>
      <p id="b" style="margin:0;height:24px">shadow beta</p>
      <a id="link" href="/shadow" style="display:block;width:140px;height:30px">Link</a>
    </body></html>"#;
    let mut browser = open("https://hit.test/page", html)?;
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        "(function(){\
          document.getElementById('link').setAttribute('href','/child');\
          document.getElementById('a').textContent='CHILD ALPHA';\
          document.getElementById('b').textContent='CHILD BETA';\
          var f=document.createElement('button');f.id='fresh';f.textContent='Fresh';\
          f.style.cssText='display:block;width:90px;height:24px';\
          document.body.appendChild(f);return 'ok';})()",
    )?;

    let fresh_point = browser.evaluate_in_frame(
        root,
        "(function(){var r=document.getElementById('fresh').getBoundingClientRect();\
         return ((r.left+r.width/2)+'\\t'+(r.top+r.height/2));})()",
    )?;
    let mut fields = fresh_point.split('\t');
    let fx: f32 = fields.next().unwrap_or("0").parse()?;
    let fy: f32 = fields.next().unwrap_or("0").parse()?;
    let fresh_hit = browser.hit_test_point(fx, fy)?;
    assert_eq!(
        fresh_hit.element_id.as_deref(),
        Some("fresh"),
        "child-created element must be hit-tested from the child"
    );

    let (lx, ly, href, _) = browser
        .visible_link_center("Link")?
        .ok_or("visible link missing")?;
    assert_eq!(href, "https://hit.test/child");
    let hover = browser.pointer_move(lx, ly, false)?;
    assert!(hover.hover_changed, "child :hover state must change");
    assert_eq!(
        hover.hovered_link.as_deref(),
        Some("https://hit.test/child")
    );
    let repeat = browser.pointer_move(lx, ly, false)?;
    assert!(!repeat.hover_changed, "repeat hover must be a child no-op");
    let click = browser.click_at(lx, ly)?;
    assert_eq!(
        click.navigation,
        Some(ClickNavigation::Load("https://hit.test/child".to_owned())),
        "child href must beat the shadow href"
    );

    let centers = browser.evaluate_in_frame(
        root,
        "(function(){var a=document.getElementById('a').getBoundingClientRect();\
         var b=document.getElementById('b').getBoundingClientRect();\
         return ((a.left+6)+'\\t'+(a.top+8)+'\\t'+(b.left+6)+'\\t'+(b.top+8));})()",
    )?;
    let coords: Vec<f32> = centers.split('\t').filter_map(|v| v.parse().ok()).collect();
    assert_eq!(coords.len(), 4, "child rects: {centers:?}");
    let _ = browser.pointer_down(coords[0], coords[1], 1)?;
    let drag = browser.pointer_move(coords[2], coords[3], true)?;
    assert!(
        drag.selection_changed,
        "drag selection must update the child"
    );
    let copied = browser.copy_root_selection_or_control_checked()?;
    assert!(!copied.blocked_secure);
    assert!(
        copied.text.contains("CHILD ALPHA") && copied.text.contains("CHILD BETA"),
        "dragged child selection must be returned: {:?}",
        copied.text
    );
    assert!(!copied.text.contains("shadow"), "{:?}", copied.text);
    browser.shutdown()?;
    Ok(())
}

#[test]
fn child_only_timers_and_raster_win_over_the_shadow() -> TestResult {
    let html = r#"<!doctype html><html><body style="margin:0">
      <div id="box" style="width:60px;height:60px;background:rgb(255,0,0)">box</div>
    </body></html>"#;
    let mut browser = open("https://anim.test/page", html)?;
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        "(function(){window.__ran=0;\
          setTimeout(function(){window.__ran=1;\
            var b=document.getElementById('box');b.textContent='fired';\
            b.style.background='rgb(0,0,255)';},40);\
          return 'ok';})()",
    )?;
    let deadline = browser.next_wake_deadline_ms(0);
    assert!(
        deadline.is_some_and(|d| d <= 40),
        "child timer deadline missing: {deadline:?}"
    );
    let outcome = browser.tick_scheduled(100, false)?;
    assert!(outcome.callbacks_ran, "child timer callback must run");
    assert!(
        outcome.dom_mutated,
        "child timer DOM mutation must be reported"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "String(window.__ran)")?,
        "1"
    );

    let raster = browser.frame_raster(root)?;
    let at = |x: u32, y: u32| -> Option<[u8; 4]> {
        let offset = usize::try_from((y * raster.width + x) * 4).ok()?;
        let pixels = raster.pixels.get(offset..offset + 4)?;
        Some([pixels[0], pixels[1], pixels[2], pixels[3]])
    };
    let pixel = at(24, 24).ok_or("missing raster pixel")?;
    assert!(
        pixel[2] > pixel[0],
        "child-painted blue box must replace stale shadow red: {pixel:?}"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn child_only_dom_mutation_survives_history_restore() -> TestResult {
    let html = r#"<!doctype html><html><body style="margin:0">
      <h1 id="mark">shadow heading</h1>
      <input id="field" value="shadow">
    </body></html>"#;
    let mut browser = open("https://history.test/a", html)?;
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        "(function(){document.getElementById('mark').textContent='child heading';\
          document.getElementById('field').value='child value';return 'ok';})()",
    )?;
    browser.navigate_root(
        "https://history.test/b",
        "<!doctype html><html><body><h1 id='b'>B</h1></body></html>",
    )?;
    let (restored, _, _) = browser.go_back()?;
    assert!(restored, "back should restore the BFCache snapshot");
    assert_eq!(
        browser.evaluate_in_frame(root, "document.getElementById('mark').textContent")?,
        "child heading",
        "history snapshot must serialize the child document"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "document.getElementById('field').value")?,
        "child value",
        "history snapshot must keep child control state"
    );
    browser.shutdown()?;
    Ok(())
}
