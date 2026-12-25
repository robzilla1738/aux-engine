#![forbid(unsafe_code)]

//! Moonshot 02 Node I regression tests covering Mac shell input controls,
//! pointer down/move/up, hover, text selection, isolated clipboard + secure
//! password-field protection, dynamic Tab order, IME marked-text composition,
//! link `preventDefault`, SPA/fragment navigation, and Back/Forward scroll +
//! focus restoration.

use ae_embed::sdk::HostSurface;
use ae_shell::clipboard;
use ae_shell::window_chrome::OmniboxEditState;
use ae_shell::{CaretMove, ClickNavigation, InteractiveBrowser, ProcessLauncher, ViewportRenderer};
use ae_shell_headless::render::RenderOptions;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The real renderer next to the test binary: these journeys read and type in
/// the child, so the in-process stub (which answers `"stub"`) is not enough.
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

fn open_test_browser(
    url: &str,
    html: &str,
) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    let surface = HostSurface::Headless {
        width: 960,
        height: 720,
    };
    Ok(InteractiveBrowser::open(surface, launcher(), url, html)?)
}

fn find_element_slot_by_id(
    browser: &InteractiveBrowser,
    target_id: &str,
) -> Result<ae_base::NodeSlot, Box<dyn std::error::Error>> {
    browser
        .with_root_document(|doc| {
            let mut stack = vec![doc.root()];
            while let Some(slot) = stack.pop() {
                if doc.node_type(slot).ok() == Some(1)
                    && doc.attribute(slot, "id").ok().flatten() == Some(target_id)
                {
                    return Some(slot);
                }
                let mut child = doc.first_child(slot).ok().flatten();
                while let Some(n) = child {
                    stack.push(n);
                    child = doc.next_sibling(n).ok().flatten();
                }
            }
            None
        })?
        .ok_or_else(|| format!("missing element #{target_id}").into())
}

#[test]
fn pointer_hover_drag_selection_and_link_prevent_default() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body style="margin:0;padding:16px;font-family:sans-serif;font-size:16px;">
  <p id="p1" style="margin:0 0 12px 0;">Alpha beta gamma</p>
  <p id="p2" style="margin:0 0 12px 0;">Delta epsilon</p>
  <a id="cancel-link" href="https://example.test/blocked" style="display:inline-block;padding:8px;">Blocked Link</a>
  <a id="go-link" href="https://example.test/dest" style="display:inline-block;padding:8px;">Go Link</a>
  <script>
    window.__blockedClicks = 0;
    document.getElementById("cancel-link").addEventListener("click", function(e) {
      window.__blockedClicks += 1;
      e.preventDefault();
    });
  </script>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/start", html)?;

    // Hover over "Go Link" sets `:hover` and reports resolved link URL.
    let (gx, gy, href, _) = browser
        .visible_link_center("Go Link")?
        .ok_or("missing Go Link")?;
    assert_eq!(href, "https://example.test/dest");
    let hover = browser.pointer_move(gx, gy, false)?;
    assert!(hover.hover_changed);
    assert_eq!(
        hover.hovered_link.as_deref(),
        Some("https://example.test/dest")
    );
    // Repeat hover at same point is a no-op (no unnecessary repaint).
    let repeat_hover = browser.pointer_move(gx, gy, false)?;
    assert!(!repeat_hover.hover_changed);

    // Clicking "Blocked Link" runs JS listener and honors `preventDefault()`.
    let (bx, by, _, _) = browser
        .visible_link_center("Blocked Link")?
        .ok_or("missing Blocked Link")?;
    let down = browser.pointer_down(bx, by, 1)?;
    assert!(down.default_allowed);
    let up = browser.pointer_up(bx, by)?;
    assert!(!up.activated);
    assert!(up.navigation.is_none());
    assert_eq!(
        browser.evaluate_in_frame(browser.root_frame(), "window.__blockedClicks")?,
        "1"
    );

    // Clicking "Go Link" via pointer_down + pointer_up follows the default link action.
    let _ = browser.pointer_down(gx, gy, 1)?;
    let go_up = browser.pointer_up(gx, gy)?;
    assert!(go_up.activated);
    assert_eq!(
        go_up.navigation,
        Some(ClickNavigation::Load(
            "https://example.test/dest".to_owned()
        ))
    );

    // Dragging across paragraphs creates a live text selection and suppresses click activation.
    let p1_slot = find_element_slot_by_id(&browser, "p1")?;
    let p2_slot = find_element_slot_by_id(&browser, "p2")?;
    let b1 = browser
        .node_bounds_in_root(p1_slot)?
        .ok_or("missing p1 bounds")?;
    let b2 = browser
        .node_bounds_in_root(p2_slot)?
        .ok_or("missing p2 bounds")?;
    let _ = browser.pointer_down(b1.x + 8.0, b1.y + 8.0, 1)?;
    let drag = browser.pointer_move(b2.x + 12.0, b2.y + 8.0, true)?;
    assert!(drag.selection_changed);
    let drag_up = browser.pointer_up(b2.x + 12.0, b2.y + 8.0)?;
    assert!(!drag_up.activated);
    let copied = browser.copy_root_selection_or_control_checked()?;
    assert!(!copied.blocked_secure);
    assert!(copied.text.contains("Alpha"));
    assert!(copied.text.contains("Delta"));

    browser.shutdown()?;
    Ok(())
}

#[test]
fn shell_input_reaches_the_page_as_trusted_native_events() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body style="margin:0;padding:16px;font-family:sans-serif;font-size:16px;">
  <button id="go" style="padding:12px;">Go</button>
  <input id="field" type="text" style="display:block;margin-top:12px;padding:8px;">
  <script>
    window.__trusted = [];
    window.__untrusted = [];
    ["pointerdown","mousedown","pointerup","mouseup","click",
     "keydown","beforeinput","input","keyup"].forEach(function(name){
      document.addEventListener(name, function(e){
        (e.isTrusted ? window.__trusted : window.__untrusted).push(name);
      }, true);
    });
    window.__scriptTrusted = new MouseEvent("click").isTrusted;
  </script>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/trusted", html)?;

    // A real pointer press through the shell activates the button with
    // trusted pointer, mouse, and click events (INPUT-01: no evaluated
    // script text anywhere on the input path).
    let go = find_element_slot_by_id(&browser, "go")?;
    let b = browser
        .node_bounds_in_root(go)?
        .ok_or("missing #go bounds")?;
    let _ = browser.pointer_down(b.x + 5.0, b.y + 5.0, 1)?;
    let _ = browser.pointer_up(b.x + 5.0, b.y + 5.0)?;

    // Focus the text field by pointer and type through the shell key path.
    let field = find_element_slot_by_id(&browser, "field")?;
    let fb = browser
        .node_bounds_in_root(field)?
        .ok_or("missing #field bounds")?;
    let _ = browser.pointer_down(fb.x + 5.0, fb.y + 5.0, 1)?;
    let _ = browser.pointer_up(fb.x + 5.0, fb.y + 5.0)?;
    assert_eq!(browser.type_into_focused("ok")?, "ok");

    // Script-constructed events stay untrusted; every native one is trusted.
    assert_eq!(
        browser.evaluate_in_frame(browser.root_frame(), "String(window.__scriptTrusted)")?,
        "false"
    );
    let trusted = browser.evaluate_in_frame(browser.root_frame(), "window.__trusted.join('|')")?;
    for expected in [
        "pointerdown",
        "mousedown",
        "pointerup",
        "mouseup",
        "click",
        "keydown",
        "beforeinput",
        "input",
    ] {
        assert!(
            trusted.contains(expected),
            "missing trusted {expected} in {trusted}"
        );
    }
    assert_eq!(
        browser.evaluate_in_frame(browser.root_frame(), "window.__untrusted.join('|')")?,
        ""
    );

    browser.shutdown()?;
    Ok(())
}

#[test]
fn dynamic_tab_order_respects_tabindex_hidden_disabled_and_keyboard_activation() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body>
  <input id="zero-first" type="text">
  <button id="disabled-btn" disabled>Disabled</button>
  <input id="neg-tab" type="text" tabindex="-1">
  <div hidden><button id="hidden-btn">Hidden</button></div>
  <button id="pos-two" tabindex="2">Second</button>
  <input id="pos-one" type="text" tabindex="1">
  <input id="cb" type="checkbox">
  <a id="kbd-link" href="https://example.test/from-enter">Enter Link</a>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/tab", html)?;

    // Sequential Tab order: tabindex=1 -> tabindex=2 -> tabindex=0 controls (skipping disabled, -1, hidden).
    let (_, f1) = browser.tab_next()?;
    assert_eq!(f1.as_deref(), Some("pos-one"));
    let (_, f2) = browser.tab_next()?;
    assert_eq!(f2.as_deref(), Some("pos-two"));
    let (_, f3) = browser.tab_next()?;
    assert_eq!(f3.as_deref(), Some("zero-first"));
    let (_, f4) = browser.tab_next()?;
    assert_eq!(f4.as_deref(), Some("cb"));

    // Space toggles focused checkbox.
    let _ = browser.activate_focused_with_key(false)?;
    assert_eq!(
        browser.evaluate_in_frame(
            browser.root_frame(),
            "document.getElementById('cb').checked"
        )?,
        "true"
    );

    // Tab to link and press Enter -> activates link navigation.
    let (_, f5) = browser.tab_next()?;
    assert_eq!(f5.as_deref(), Some("kbd-link"));
    let nav = browser.activate_focused_with_key(true)?;
    assert_eq!(
        nav,
        Some(ClickNavigation::Load(
            "https://example.test/from-enter".to_owned()
        ))
    );

    // Shift+Tab walks backward cleanly.
    let (_, prev) = browser.tab_prev()?;
    assert_eq!(prev.as_deref(), Some("cb"));

    browser.shutdown()?;
    Ok(())
}

#[test]
fn disabled_fieldset_optgroup_and_option_are_not_tab_stops() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body>
  <button id="first">First</button>
  <fieldset id="fs-on" tabindex="0"><legend>On</legend></fieldset>
  <fieldset id="fs-off" disabled tabindex="0"><legend>Off</legend></fieldset>
  <fieldset id="fs-wrap" disabled>
    <legend><button id="legend-btn">Legend</button></legend>
    <button id="barred-btn">Barred</button>
  </fieldset>
  <select id="sel" multiple>
    <optgroup id="og-on" tabindex="0" label="On">
      <option id="opt-on" tabindex="0">one</option>
    </optgroup>
    <optgroup id="og-off" disabled tabindex="0" label="Off">
      <option id="opt-off-option" tabindex="0">two</option>
    </optgroup>
    <option id="opt-off" disabled tabindex="0">three</option>
  </select>
  <button id="last">Last</button>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/disabled", html)?;
    let mut seen = Vec::new();
    for _ in 0..10 {
        let (_, focused) = browser.tab_next()?;
        let Some(id) = focused else {
            break;
        };
        if seen.contains(&id) {
            break;
        }
        seen.push(id);
    }
    assert_eq!(
        seen,
        [
            "first",
            "fs-on",
            "legend-btn",
            "sel",
            "og-on",
            "opt-on",
            "last"
        ]
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn select_all_copy_cut_paste_ime_and_password_field_protection() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body>
  <input id="user" type="text" value="hello">
  <input id="secret" type="password">
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/form", html)?;

    // Focus #user via Tab, select all (Cmd+A), copy (isolated), replace via typing, cut, and IME compose.
    let (_, id) = browser.tab_next()?;
    assert_eq!(id.as_deref(), Some("user"));
    assert!(browser.select_all_in_root()?);
    let copy_ok = browser.copy_root_selection_or_control_checked()?;
    assert!(!copy_ok.blocked_secure);
    assert_eq!(copy_ok.text, "hello");
    clipboard::write_isolated_memory(&copy_ok.text)?;
    assert_eq!(clipboard::read_isolated_memory()?, "hello");

    // Typing replaces the active selection.
    assert_eq!(browser.type_into_focused("aux")?, "aux");
    assert!(browser.move_caret_in_focused(CaretMove::Home, false)?);
    assert!(browser.move_caret_in_focused(CaretMove::Right, true)?);
    let cut = browser.cut_in_focused()?;
    assert!(!cut.blocked_secure);
    assert_eq!(cut.text, "a");
    assert_eq!(browser.focused_control_value()?.as_deref(), Some("ux"));

    // Marked-text (IME) composition: preedit -> commit, then preedit -> Escape cancel.
    assert!(browser.move_caret_in_focused(CaretMove::End, false)?);
    assert_eq!(
        browser.ime_preedit_in_focused("にほん", (0, 3))?,
        "uxにほん"
    );
    assert!(browser.has_marked_text());
    assert_eq!(browser.ime_commit_in_focused(Some("日本"))?, "ux日本");
    assert!(!browser.has_marked_text());
    assert_eq!(browser.ime_preedit_in_focused("´", (0, 1))?, "ux日本´");
    assert!(browser.ime_cancel_in_focused()?);
    assert_eq!(browser.focused_control_value()?.as_deref(), Some("ux日本"));

    // Omnibox marked-text composition obeys the same contract.
    let mut omnibox = OmniboxEditState::new("https://");
    omnibox.set_marked_text("´");
    assert!(omnibox.has_marked_text());
    assert_eq!(omnibox.text, "https://´");
    omnibox.commit_marked_text(Some("é"));
    assert!(!omnibox.has_marked_text());
    assert_eq!(omnibox.text, "https://é");
    omnibox.set_marked_text("˜");
    assert!(omnibox.cancel_marked_text());
    assert_eq!(omnibox.text, "https://é");

    // Focus #secret (<input type="password">): copy & cut MUST be blocked and plaintext MUST NOT reflect to HTML attribute.
    let (_, pw_id) = browser.tab_next()?;
    assert_eq!(pw_id.as_deref(), Some("secret"));
    assert!(browser.is_focused_secure_field());
    assert_eq!(browser.type_into_focused("TopSecret!99")?, "TopSecret!99");
    let pw_copy = browser.copy_root_selection_or_control_checked()?;
    assert!(pw_copy.blocked_secure);
    assert_eq!(pw_copy.text, "");
    let pw_cut = browser.cut_in_focused()?;
    assert!(pw_cut.blocked_secure);
    assert_eq!(pw_cut.text, "");
    let serialized = browser.checkpoint_root_document()?;
    assert!(
        !serialized.contains("TopSecret!99"),
        "password plaintext must never serialize into HTML attributes"
    );

    browser.shutdown()?;
    Ok(())
}

#[test]
fn spa_push_state_fragment_and_back_forward_restore_scroll_and_focus() -> TestResult {
    let page_a = r#"<!doctype html>
<html>
<body style="height:2400px;margin:0;padding:16px;">
  <input id="search-box" type="text" value="rust">
  <button id="spa-btn" style="margin-top:20px;">Go SPA</button>
  <div id="section2" style="margin-top:900px;">Section 2</div>
  <script>
    document.getElementById("spa-btn").addEventListener("click", function() {
      history.pushState({ page: 2 }, "", "/route-2");
    });
  </script>
</body>
</html>"#;
    let page_b = r#"<!doctype html>
<html>
<body style="height:1800px;margin:0;padding:16px;">
  <input id="page-b-input" type="text" value="second">
</body>
</html>"#;
    let mut browser = open_test_browser("https://app.test/home", page_a)?;

    // Focus #search-box and scroll down before SPA pushState.
    let (_, f1) = browser.tab_next()?;
    assert_eq!(f1.as_deref(), Some("search-box"));
    browser.scroll_to(0, 320)?;
    assert_eq!(browser.frame_scroll(browser.root_frame())?, (0, 320));

    // Trigger same-origin SPA pushState -> updates URL and pushes session history entry.
    let _ = browser.evaluate_in_frame(
        browser.root_frame(),
        "history.pushState({ step: 2 }, '', '/route-2')",
    )?;
    let spa_url = browser.sync_root_spa_url();
    assert_eq!(spa_url.as_deref(), Some("https://app.test/route-2"));
    assert!(browser.history().can_go_back());

    // Navigate to fragment #section2, then cross-document to page_b.
    let _ = browser.navigate_fragment("https://app.test/route-2#section2")?;
    assert_eq!(browser.current_url(), "https://app.test/route-2#section2");
    let _ = browser.navigate_root("https://other.test/page-b", page_b)?;
    assert_eq!(browser.current_url(), "https://other.test/page-b");

    // Back -> restores page_a (BFCache) at route-2#section2, then Back -> route-2, then Back -> /home with scroll=320 & focus=#search-box!
    let (restored, _, _) = browser.go_back()?;
    assert!(restored);
    assert_eq!(browser.current_url(), "https://app.test/route-2#section2");

    let (_, _, _) = browser.go_back()?;
    assert_eq!(browser.current_url(), "https://app.test/route-2");

    let (_, _, _) = browser.go_back()?;
    assert_eq!(browser.current_url(), "https://app.test/home");
    assert_eq!(browser.frame_scroll(browser.root_frame())?, (0, 320));
    assert_eq!(browser.focused_element_id().as_deref(), Some("search-box"));

    // Forward restores route-2 cleanly.
    let (_, _, _) = browser.go_forward()?;
    assert_eq!(browser.current_url(), "https://app.test/route-2");

    browser.shutdown()?;
    Ok(())
}

fn render_viewport_frame(
    browser: &InteractiveBrowser,
    renderer: &mut ViewportRenderer,
    width: f64,
    height: f64,
) -> TestResult {
    let mut options = RenderOptions::new(width);
    options.viewport_height = height;
    options.canvas_covers_viewport = true;
    browser.with_root_document(|document| {
        let _ = renderer.render_document_view_borrowed(document, &options)?;
        Ok::<(), String>(())
    })??;
    Ok(())
}

#[test]
fn renderer_hit_test_scene_tracks_transformed_links_and_activation() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body style="margin:0;padding:0;font-family:sans-serif;font-size:16px;">
  <div style="width:140px;height:40px;transform:translate(220px, 140px);">
    <a id="moved-link" href="https://example.test/moved" style="display:block;width:140px;height:40px;line-height:40px;">Moved Link</a>
  </div>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/start", html)?;
    let mut renderer = ViewportRenderer::new();
    render_viewport_frame(&browser, &mut renderer, 960.0, 720.0)?;

    // Cached HitTestScene locates the link at its CSS-transformed coordinates, not (0, 0).
    let (vx, vy, href, _) = browser
        .visible_link_center_with_renderer(&renderer, "Moved Link")?
        .ok_or("missing Moved Link in painted HitTestScene")?;
    assert_eq!(href, "https://example.test/moved");
    assert!(
        vx > 220.0 && vy > 140.0,
        "expected transformed center past (220, 140), got ({vx}, {vy})"
    );
    assert_eq!(
        browser.link_at_point_with_renderer(&renderer, 20.0, 20.0)?,
        None,
        "untransformed origin should not hit the translated link"
    );
    assert_eq!(
        browser
            .link_at_point_with_renderer(&renderer, vx, vy)?
            .as_deref(),
        Some("https://example.test/moved")
    );

    let hover = browser.pointer_move_with_renderer(&renderer, vx, vy, false)?;
    assert_eq!(
        hover.hovered_link.as_deref(),
        Some("https://example.test/moved")
    );
    let _ = browser.pointer_down_with_renderer(&renderer, vx, vy, 1)?;
    let up = browser.pointer_up_with_renderer(&renderer, vx, vy)?;
    assert!(up.activated);
    assert_eq!(
        up.navigation,
        Some(ClickNavigation::Load(
            "https://example.test/moved".to_owned()
        ))
    );

    browser.shutdown()?;
    Ok(())
}

#[test]
fn renderer_scroll_routes_nested_overflow_container_before_root_chaining() -> TestResult {
    let html = r#"<!doctype html>
<html>
<body style="margin:0;padding:0;height:2000px;">
  <div id="scroller" style="width:320px;height:160px;overflow-y:auto;">
    <div style="height:480px;">Tall scrollable inner panel</div>
  </div>
</body>
</html>"#;
    let mut browser = open_test_browser("https://example.test/scroll", html)?;
    let mut renderer = ViewportRenderer::new();
    render_viewport_frame(&browser, &mut renderer, 960.0, 720.0)?;

    let scroller_slot = find_element_slot_by_id(&browser, "scroller")?;
    // First wheel event over #scroller scrolls the nested container, leaving root at 0.
    browser.scroll_at_with_renderer(&renderer, 120.0, 80.0, 0.0, 100.0)?;
    let inner_after_first =
        browser.with_root_document(|doc| doc.element_scroll_offset(scroller_slot))?;
    assert!(
        inner_after_first.1 > 0.0,
        "expected nested overflow container to scroll, got {inner_after_first:?}"
    );
    assert_eq!(browser.frame_scroll(browser.root_frame())?, (0, 0));

    // Scroll nested container all the way to its bottom limit, re-render, then scroll again -> chains to root.
    browser.scroll_at_with_renderer(&renderer, 120.0, 80.0, 0.0, 1000.0)?;
    render_viewport_frame(&browser, &mut renderer, 960.0, 720.0)?;
    browser.scroll_at_with_renderer(&renderer, 120.0, 80.0, 0.0, 120.0)?;
    let (_, root_y) = browser.frame_scroll(browser.root_frame())?;
    assert!(
        root_y > 0,
        "expected wheel scroll at nested bottom boundary to chain to root, got root_y={root_y}"
    );

    browser.shutdown()?;
    Ok(())
}
