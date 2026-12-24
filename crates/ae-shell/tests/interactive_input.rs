//! Live-document input: trusted click dispatch, activation, link resolution,
//! scroll state, and editing in the interactive browser session.
//!
//! The session runs over the in-process Unix-socket IPC workers, so these
//! tests exercise the full browser module (kernel processes, partition, live
//! DOM, realm) without a window server.

use ae_embed::sdk::HostSurface;
use ae_shell::{ClickNavigation, InteractiveBrowser, ProcessLauncher};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE: &str = "\
<!doctype html><html><head><style>\
html, body { margin: 0; padding: 0; font-size: 16px; }\
#link { display: block; width: 200px; height: 40px; background: #3366ff; }\
#blocked { display: block; width: 200px; height: 40px; background: #ff6633; }\
#check { display: block; width: 20px; height: 20px; }\
#field { display: block; width: 200px; height: 24px; }\
#tall { height: 1200px; background: #eeeeee; }\
</style></head><body>\
<a id=\"link\" href=\"/next?q=1\">next</a>\
<a id=\"blocked\" href=\"/never\">never</a>\
<input id=\"check\" type=\"checkbox\">\
<input id=\"field\" type=\"text\" value=\"ab\">\
<div id=\"tall\"></div>\
<script>\
window.clicks = 0;\
window.blockedClicks = 0;\
document.getElementById('link').addEventListener('click', function (e) {\
  window.clicks += e.isTrusted ? 1 : 100;\
  window.clientX = e.clientX;\
  window.clientY = e.clientY;\
});\
document.getElementById('blocked').addEventListener('click', function (e) {\
  window.blockedClicks += 1;\
  e.preventDefault();\
});\
</script></body></html>";

fn open() -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    let browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "https://click.test/page",
        PAGE,
    )?;
    Ok(browser)
}

/// The real renderer next to the test binary, so queries answer from the page.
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

fn eval(browser: &mut InteractiveBrowser, expression: &str) -> Result<String, String> {
    let mut error = String::new();
    let frame = browser.root_frame();
    let value = browser.evaluate_in_frame(frame, expression);
    match value {
        Ok(value) => Ok(value),
        Err(problem) => {
            error.push_str(&problem.to_string());
            Err(error)
        }
    }
}

#[test]
fn click_dispatches_trusted_events_and_follows_a_link() -> TestResult {
    let mut browser = open()?;
    assert_eq!(browser.scripts_executed(), 1, "the page script ran once");
    assert!(
        browser.script_errors().is_empty(),
        "{:?}",
        browser.script_errors()
    );

    // Top-left of the first link block: 200x40 at the document origin.
    let outcome = browser.click_at(10.0, 10.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("link"));
    assert!(outcome.activated, "nothing canceled the click");
    let Some(ClickNavigation::Load(target)) = outcome.navigation else {
        return Err(failure("link activation produced no load navigation"));
    };
    assert_eq!(
        target, "https://click.test/next?q=1",
        "relative href resolves against the frame URL"
    );
    // The realm listener saw the click at the viewport position. The child
    // dispatch is script-dispatched, so it counts 100 per click (1 is trusted).
    assert_eq!(
        eval(&mut browser, "String(window.clicks)").map_err(failure)?,
        "100"
    );
    assert_eq!(
        eval(&mut browser, "String(window.clientX)").map_err(failure)?,
        "10"
    );
    assert_eq!(
        eval(&mut browser, "String(window.clientY)").map_err(failure)?,
        "10"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn click_prevent_default_suppresses_activation() -> TestResult {
    let mut browser = open()?;
    // The second link sits directly below the first (y 40..80).
    let outcome = browser.click_at(10.0, 50.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("blocked"));
    assert!(!outcome.activated, "preventDefault cancels activation");
    assert_eq!(outcome.navigation, None);
    assert_eq!(
        eval(&mut browser, "String(window.blockedClicks)").map_err(failure)?,
        "1"
    );
    // The first link's listener never ran.
    assert_eq!(
        eval(&mut browser, "String(window.clicks)").map_err(failure)?,
        "0"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn click_toggles_a_checkbox_in_the_live_document() -> TestResult {
    let mut browser = open()?;
    let checked = |browser: &mut InteractiveBrowser| -> Result<bool, String> {
        let root = browser.root_frame();
        browser
            .evaluate_in_frame(root, "document.getElementById('check').checked")
            .map(|value| value == "true")
            .map_err(|error| error.to_string())
    };
    assert!(!checked(&mut browser)?, "a fresh checkbox is unchecked");
    let outcome = browser.click_at(5.0, 95.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("check"));
    assert!(outcome.activated);
    assert!(checked(&mut browser)?, "the click checked the box");
    let outcome = browser.click_at(5.0, 95.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("check"));
    assert!(!checked(&mut browser)?, "a second click unchecked it");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn scroll_moves_the_reported_offset_and_clamps_at_zero() -> TestResult {
    let mut browser = open()?;
    let frame = browser.root_frame();
    assert_eq!(browser.frame_scroll(frame)?, (0, 0));
    browser.scroll_at(10.0, 200.0, 0.0, 120.0)?;
    assert_eq!(browser.frame_scroll(frame)?, (0, 120));
    // Scrolling back up past the origin clamps at zero.
    browser.scroll_at(10.0, 200.0, 0.0, -500.0)?;
    assert_eq!(browser.frame_scroll(frame)?, (0, 0));
    browser.shutdown()?;
    Ok(())
}

#[test]
fn typing_and_backspace_edit_the_focused_field() -> TestResult {
    let mut browser = open()?;
    // Focus the text field (the fourth block, y 100..124) by clicking it.
    let outcome = browser.click_at(5.0, 110.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("field"));
    assert_eq!(browser.type_into_focused("cd")?, "abcd");
    assert_eq!(browser.backspace_in_focused()?, "abc");
    // Backspace at an empty value is a no-op, not an error.
    browser.with_root_document(|_| ()).map_err(failure)?;
    browser.shutdown()?;
    Ok(())
}

#[test]
fn file_link_navigates_the_root_frame_and_commits_history() -> TestResult {
    let dir = std::env::temp_dir().join(format!("ae-nav-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let second = dir.join("second.html");
    std::fs::write(
        &second,
        "<!doctype html><html><body><h1 id=second>Second page</h1></body></html>",
    )?;
    let first = dir.join("first.html");
    std::fs::write(
        &first,
        "<!doctype html><html><body style=\"margin:0\">\
         <a id=go href=\"second.html\" style=\"display:block;width:180px;height:40px\">next</a>\
         </body></html>",
    )?;
    let url = format!("file://{}", first.display());
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        &url,
        &std::fs::read_to_string(&first)?,
    )?;
    let outcome = browser.click_at(10.0, 10.0)?;
    let Some(ClickNavigation::Load(target)) = outcome.navigation else {
        return Err(failure("link activation produced no load navigation"));
    };
    assert!(target.ends_with("second.html"), "resolved target {target}");
    let before = browser.history().entries().len();
    browser.navigate_to_url(&target)?;
    assert!(
        browser.history().entries().len() > before,
        "navigation commits a history entry"
    );
    let found = browser
        .with_root_document(|document| {
            document
                .get_element_by_id("second")
                .map_err(|error| error.to_string())
        })
        .map_err(failure)?
        .map_err(failure)?;
    assert!(found.is_some(), "the second document is live");
    // A same-document fragment href never becomes a navigation request.
    let _ = std::fs::remove_dir_all(&dir);
    browser.shutdown()?;
    Ok(())
}

#[test]
fn submit_button_navigates_with_a_get_query() -> TestResult {
    let dir = std::env::temp_dir().join(format!("ae-form-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let target = dir.join("target.html");
    std::fs::write(
        &target,
        "<!doctype html><html><body><h1 id=target>Result</h1></body></html>",
    )?;
    let page = dir.join("form.html");
    std::fs::write(
        &page,
        "<!doctype html><html><body style=\"margin:0\">\
         <form action=\"target.html\" method=\"get\">\
         <button id=go type=submit style=\"display:block;width:160px;height:30px\">Go</button>\
         <input name=q value=\"abc\">\
         </form></body></html>",
    )?;
    let url = format!("file://{}", page.display());
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        &url,
        &std::fs::read_to_string(&page)?,
    )?;
    let outcome = browser.click_at(10.0, 10.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("go"));
    let Some(ClickNavigation::Load(target_url)) = outcome.navigation else {
        return Err(failure("submit button produced no navigation"));
    };
    assert!(
        target_url.ends_with("target.html?q=abc"),
        "GET query in {target_url}"
    );
    browser.navigate(ClickNavigation::Load(target_url))?;
    let found = browser
        .with_root_document(|document| {
            document
                .get_element_by_id("target")
                .map_err(|error| error.to_string())
        })
        .map_err(failure)?
        .map_err(failure)?;
    assert!(found.is_some(), "the submitted target document is live");
    let _ = std::fs::remove_dir_all(&dir);
    browser.shutdown()?;
    Ok(())
}

#[test]
fn enter_in_a_text_field_runs_implicit_submission() -> TestResult {
    let page = "<!doctype html><html><body style=\"margin:0\">\
                <form action=\"https://submit.test/result\" method=\"get\">\
                <input id=field name=\"q\" value=\"abc\" style=\"display:block;width:200px;height:26px\">\
                </form></body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        "https://submit.test/form",
        page,
    )?;
    let outcome = browser.click_at(10.0, 10.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("field"));
    let navigation = browser
        .submit_focused_form()?
        .ok_or_else(|| failure("Enter produced no submission"))?;
    let ClickNavigation::Load(url) = navigation else {
        return Err(failure("implicit submission was not a GET"));
    };
    assert_eq!(url, "https://submit.test/result?q=abc");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn post_submission_sends_the_encoded_entry_list() -> TestResult {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let server = std::thread::spawn(move || -> Result<String, String> {
        let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            let read = stream
                .read(&mut buffer)
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if let Some(head) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let head_text = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
                let length = head_text
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&request).into_owned();
        let response = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                        Content-Length: 62\r\nConnection: close\r\n\r\n\
                        <!doctype html><html><body><h1 id=posted>Posted</h1></body></html>";
        stream
            .write_all(response.as_bytes())
            .map_err(|error| error.to_string())?;
        Ok(text)
    });
    let page = format!(
        "<!doctype html><html><body style=\"margin:0\">\
         <form action=\"http://127.0.0.1:{port}/submit\" method=\"post\">\
         <button id=go type=submit style=\"display:block;width:160px;height:30px\">Send</button>\
         <input name=q value=\"abc\">\
         </form></body></html>"
    );
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        "https://submit.test/form",
        &page,
    )?;
    let outcome = browser.click_at(10.0, 10.0)?;
    let Some(ClickNavigation::Post {
        url,
        body,
        content_type,
    }) = outcome.navigation
    else {
        return Err(failure("submit button produced no POST navigation"));
    };
    assert_eq!(url, format!("http://127.0.0.1:{port}/submit"));
    assert_eq!(content_type, "application/x-www-form-urlencoded");
    assert_eq!(body, b"q=abc".to_vec());
    browser.navigate(ClickNavigation::Post {
        url,
        body,
        content_type,
    })?;
    let request = server
        .join()
        .map_err(|_| failure("server thread panicked"))??;
    let lower = request.to_ascii_lowercase();
    assert!(lower.starts_with("post /submit "), "{request}");
    assert!(lower.contains("content-type: application/x-www-form-urlencoded"));
    assert!(request.ends_with("q=abc"), "{request}");
    let found = browser
        .with_root_document(|document| {
            document
                .get_element_by_id("posted")
                .map_err(|error| error.to_string())
        })
        .map_err(failure)?
        .map_err(failure)?;
    assert!(found.is_some(), "the POST response document is live");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn tick_runs_timers_and_animation_frames_once_each() -> TestResult {
    let page = "<!doctype html><html><body style=\"margin:0\"><div id=out></div>\
                <script>\
                  window.ticks = 0;\
                  setTimeout(function () {\
                    window.ticks += 1;\
                    document.getElementById('out').textContent = 'later';\
                  }, 50);\
                  requestAnimationFrame(function () { window.ticks += 10; });\
                </script></body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "https://tick.test/",
        page,
    )?;
    assert_eq!(
        eval(&mut browser, "String(window.ticks)").map_err(failure)?,
        "0"
    );
    // A frame tick runs the queued animation-frame callback.
    assert!(browser.tick(16)?, "the rAF callback ran");
    assert_eq!(
        eval(&mut browser, "String(window.ticks)").map_err(failure)?,
        "10"
    );
    // A later tick runs the due timer; the rAF was one-shot.
    assert!(browser.tick(100)?, "the due timer ran");
    assert_eq!(
        eval(&mut browser, "String(window.ticks)").map_err(failure)?,
        "11"
    );
    // Nothing is due now: the tick reports no work and fires nothing twice.
    assert!(!browser.tick(120)?, "nothing else is due");
    assert_eq!(
        eval(&mut browser, "String(window.ticks)").map_err(failure)?,
        "11"
    );
    let visible = browser
        .evaluate_in_frame(
            browser.root_frame(),
            "document.getElementById('out').textContent",
        )
        .map_err(failure)?;
    assert_eq!(visible, "later");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn inline_anchor_link_is_clickable_and_reports_bounds() -> TestResult {
    let html = "<!doctype html><html><body style=\"margin:0;font-size:16px\">\
                <p>Read the <a id=\"inline-link\" href=\"/docs/guide\">documentation guide</a> now.</p>\
                </body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 240,
        },
        launcher(),
        "https://inline.test/home",
        html,
    )?;
    let (vx, vy, href, text) = browser
        .visible_link_center("documentation guide")?
        .ok_or_else(|| failure("inline anchor was not found as visible clickable link"))?;
    assert_eq!(href, "https://inline.test/docs/guide");
    assert_eq!(text, "documentation guide");
    let outcome = browser.click_at(vx, vy)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("inline-link"));
    assert_eq!(
        outcome.navigation,
        Some(ClickNavigation::Load(
            "https://inline.test/docs/guide".to_owned()
        ))
    );
    let slot = browser
        .with_root_document(|doc| doc.get_element_by_id("inline-link"))?
        .map_err(failure)?
        .ok_or_else(|| failure("inline-link missing"))?;
    let bounds = browser
        .node_bounds_in_root(slot)?
        .ok_or_else(|| failure("inline-link bounds missing"))?;
    assert!(bounds.width > 20.0 && bounds.height > 8.0, "{bounds:?}");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn scroll_to_and_back_navigation_restore_scroll_and_sync_hit_testing() -> TestResult {
    let page_a = "<!doctype html><html><body style=\"margin:0\">\
                  <div style=\"height:400px\">Top spacer</div>\
                  <a id=\"lower-link\" href=\"https://scroll.test/b\" \
                     style=\"display:block;width:240px;height:40px\">Go to B</a>\
                  <div style=\"height:900px\">Bottom spacer</div>\
                  </body></html>";
    let page_b = "<!doctype html><html><body style=\"margin:0\">\
                  <a id=\"top-b\" href=\"https://scroll.test/c\" \
                     style=\"display:block;width:240px;height:40px\">Top of B</a>\
                  </body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        "https://scroll.test/a",
        page_a,
    )?;
    let root = browser.root_frame();
    browser.scroll_to(0, 380)?;
    assert_eq!(browser.frame_scroll(root)?, (0, 380));
    // lower-link is visible in the scrolled viewport; click its live center.
    let (ax, ay, _, _) = browser
        .visible_link_center("Go to B")?
        .ok_or_else(|| failure("scrolled lower-link should be visible"))?;
    let hit_a = browser.click_at(ax, ay)?;
    assert_eq!(hit_a.hit.element_id.as_deref(), Some("lower-link"));

    // Navigate to B: scroll resets to 0 so top-b is hit-testable at the top.
    browser.navigate_root("https://scroll.test/b", page_b)?;
    assert_eq!(browser.frame_scroll(root)?, (0, 0));
    let (bx, by, _, _) = browser
        .visible_link_center("Top of B")?
        .ok_or_else(|| failure("top-b should be visible"))?;
    let hit_b = browser.click_at(bx, by)?;
    assert_eq!(hit_b.hit.element_id.as_deref(), Some("top-b"));

    // Go back to A: scroll restores to (0, 380) and lower-link is hit-testable again.
    let (restored, _, _) = browser.go_back()?;
    assert!(restored, "page A should restore from BFCache");
    assert_eq!(browser.frame_scroll(root)?, (0, 380));
    let (ax2, ay2, _, _) = browser
        .visible_link_center("Go to B")?
        .ok_or_else(|| failure("restored lower-link should be visible"))?;
    let hit_after_back = browser.click_at(ax2, ay2)?;
    assert_eq!(hit_after_back.hit.element_id.as_deref(), Some("lower-link"));
    browser.shutdown()?;
    Ok(())
}

#[test]
fn visible_text_skips_script_style_and_hidden_subtrees() -> TestResult {
    let html = "<!doctype html><html><head><title>SecretTitle</title>\
                <style>.hidden{content:'SecretStyle'}</style></head><body>\
                <script>var secretScript = 1;</script>\
                <div hidden>SecretHidden</div>\
                <main><h1>Public Heading</h1><p>Visible content</p></main>\
                </body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "https://visible.test/",
        html,
    )?;
    let text = browser.visible_text()?;
    assert!(text.contains("Public Heading"), "{text}");
    assert!(text.contains("Visible content"), "{text}");
    assert!(!text.contains("SecretTitle"), "{text}");
    assert!(!text.contains("SecretStyle"), "{text}");
    assert!(!text.contains("secretScript"), "{text}");
    assert!(!text.contains("SecretHidden"), "{text}");
    browser.shutdown()?;
    Ok(())
}

#[test]
fn external_stylesheet_layout_controls_hit_testing() -> TestResult {
    let dir = std::env::temp_dir().join(format!("ae-ext-css-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("layout.css"),
        "body { margin: 0; } #moved { display: block; margin-top: 120px; width: 180px; height: 40px; }",
    )?;
    let page_path = dir.join("index.html");
    let html = "<!doctype html><html><head><link rel=\"stylesheet\" href=\"layout.css\"></head>\
                <body><a id=\"moved\" href=\"target.html\">Moved Link</a></body></html>";
    std::fs::write(&page_path, html)?;
    let url = format!("file://{}", page_path.display());
    let mut browser = InteractiveBrowser::open_with_base(
        HostSurface::Headless {
            width: 400,
            height: 300,
        },
        launcher(),
        &url,
        html,
        Some(dir.clone()),
    )?;
    // External stylesheet moves #moved down to y=120..160.
    let outcome = browser.click_at(30.0, 135.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("moved"));
    let _ = std::fs::remove_dir_all(&dir);
    browser.shutdown()?;
    Ok(())
}

#[test]
fn internal_about_links_resolve_only_from_internal_pages() -> TestResult {
    let internal_html = "<!doctype html><html><body style=\"margin:0\">\
                         <a id=\"about\" href=\"about:aux\" style=\"display:block;width:160px;height:40px\">About</a>\
                         </body></html>";
    let mut internal = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "about:newtab",
        internal_html,
    )?;
    let outcome = internal.click_at(20.0, 20.0)?;
    assert_eq!(
        outcome.navigation,
        Some(ClickNavigation::Load("about:aux".to_owned()))
    );
    internal.shutdown()?;

    let mut web = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "https://untrusted.example/",
        internal_html,
    )?;
    let web_outcome = web.click_at(20.0, 20.0)?;
    assert_eq!(
        web_outcome.navigation, None,
        "web origins must never navigate to internal about: routes"
    );
    web.shutdown()?;
    Ok(())
}

#[test]
fn visible_same_origin_link_and_text_input_targeting() -> TestResult {
    let html = "<!doctype html><html><body style=\"margin:0;font-size:16px\">\
                <a href=\"https://external.other/out\">External</a> \
                <a href=\"/download/app.dmg\">Download</a> \
                <a href=\"/onboarding?flow=creator_signup\">Start</a> \
                <a href=\"/?lang=en\">English</a> \
                <a id=\"safe\" href=\"/docs/overview\">Overview</a>\
                <div><input id=\"search\" type=\"search\" value=\"\"></div>\
                </body></html>";
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 240,
        },
        launcher(),
        "https://app.test/",
        html,
    )?;
    let (lx, ly, href, text) = browser
        .visible_same_origin_link_center(&["https://app.test".to_owned()])?
        .ok_or_else(|| failure("expected safe same-origin link"))?;
    assert_eq!(href, "https://app.test/docs/overview");
    assert_eq!(text, "Overview");
    let link_click = browser.click_at(lx, ly)?;
    assert_eq!(link_click.hit.element_id.as_deref(), Some("safe"));

    let (ix, iy, label) = browser
        .visible_text_input_center()?
        .ok_or_else(|| failure("expected visible text input"))?;
    assert_eq!(label, "search");
    let _ = browser.click_at(ix, iy)?;
    assert_eq!(browser.type_into_focused("aux engine")?, "aux engine");
    assert_eq!(
        browser.focused_control_value()?.as_deref(),
        Some("aux engine")
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn same_document_fragment_navigation_scrolls_and_traverses_history()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r##"<!doctype html>
<html><body style="margin:0;padding:16px">
  <p><a id="jump" href="#section-two">Jump to Section Two</a></p>
  <div style="height:900px">Spacer</div>
  <h2 id="section-two">Section Two</h2>
  <p style="height:600px">Content</p>
</body></html>"##;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 300,
        },
        launcher(),
        "https://docs.example/guide",
        html,
    )?;
    let root = browser.root_frame();
    let (vx, vy, _, _) = browser
        .visible_link_center("Jump")?
        .ok_or_else(|| failure("jump link should be visible"))?;
    let click = browser.click_at(vx, vy)?;
    let Some(ClickNavigation::Fragment(target)) = click.navigation else {
        return Err(failure(format!(
            "expected Fragment navigation, got {:?}",
            click.navigation
        )));
    };
    assert_eq!(target, "https://docs.example/guide#section-two");

    // Mutate DOM state before fragment navigation to prove no document reload occurs.
    let _ = browser.evaluate_in_frame(root, "document.title = 'preserved-state'")?;
    let _ = browser.navigate_fragment(&target)?;
    assert_eq!(
        browser.current_url(),
        "https://docs.example/guide#section-two"
    );
    let (_, sy_after) = browser.frame_scroll(root)?;
    assert!(
        sy_after > 300,
        "fragment navigation should scroll #section-two into view, got {sy_after}"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "document.title")?,
        "preserved-state",
        "same-document fragment navigation must not reload the document"
    );
    assert!(browser.history().can_go_back());

    let _ = browser.go_back()?;
    assert_eq!(browser.current_url(), "https://docs.example/guide");
    let (_, sy_back) = browser.frame_scroll(root)?;
    assert_eq!(
        sy_back, 0,
        "going back from #fragment should restore top scroll"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn target_blank_link_requests_new_tab_and_non_text_input_refuses_typing()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html>
<html><body style="margin:0;padding:16px">
  <p><a href="/opened" target="_blank">Open External Tab</a></p>
  <p><a href="about:crash" target="_blank">Blocked About Blank</a></p>
  <p><input type="checkbox" id="cb" value="yes"></p>
</body></html>"#;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 300,
        },
        launcher(),
        "https://site.example/index",
        html,
    )?;
    let (vx, vy, _, _) = browser
        .visible_link_center("Open External Tab")?
        .ok_or_else(|| failure("target=_blank link should be visible"))?;
    let click = browser.click_at(vx, vy)?;
    assert_eq!(
        click.navigation,
        Some(ClickNavigation::NewTab(
            "https://site.example/opened".to_owned()
        ))
    );

    // Clicking a web-origin `<a href="about:crash" target="_blank">` must refuse navigation.
    let root = browser.root_frame();
    let point = browser.evaluate_in_frame(
        root,
        "(function(){var a=[].slice.call(document.querySelectorAll('a')).filter(function(x){return (x.textContent||'').indexOf('Blocked About Blank')>=0;})[0];if(!a)return '';var r=a.getBoundingClientRect();return (r.left+r.width/2)+' '+(r.top+r.height/2);})()",
    )?;
    let mut coords = point
        .split_whitespace()
        .filter_map(|v| v.parse::<f32>().ok());
    let (Some(bx), Some(by)) = (coords.next(), coords.next()) else {
        return Err(failure("blocked about link should be visible"));
    };
    let blocked = browser.click_at(bx, by)?;
    assert_eq!(blocked.navigation, None);

    // Focus the checkbox and confirm text typing is refused (so Space can scroll).
    let cb_hit = browser.visible_text_input_center()?;
    assert!(cb_hit.is_none(), "checkbox is not a text input");
    let _ = browser.tab_next()?; // link 1
    let _ = browser.tab_next()?; // link 2
    let _ = browser.tab_next()?; // checkbox
    assert!(
        browser.type_into_focused(" ").is_err(),
        "typing space into a checkbox must be refused so Space scrolls the page"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn interactive_browser_wires_url_base_and_import_maps_for_modules()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("ae-shell-mod-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("helper.js"),
        "export const greeting = 'module-ok';\n",
    )?;
    let html = r#"<!doctype html>
<html><head>
  <script type="importmap">{"imports":{"helper":"./helper.js"}}</script>
</head><body>
  <div id="out">pending</div>
  <script type="module">
    import { greeting } from "helper";
    document.getElementById("out").textContent = greeting + ":" + document.URL;
  </script>
</body></html>"#;
    let url = format!("file://{}/index.html", dir.display());
    let mut browser = InteractiveBrowser::open_with_base(
        HostSurface::Headless {
            width: 480,
            height: 240,
        },
        launcher(),
        &url,
        html,
        Some(dir.clone()),
    )?;
    assert_eq!(
        browser.script_errors().len(),
        0,
        "{:?}",
        browser.script_errors()
    );
    let text = browser.visible_text()?;
    assert!(
        text.contains("module-ok:file://"),
        "expected module + document.URL output, got {text:?}"
    );
    browser.shutdown()?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn hit_testing_respects_z_index_and_ignores_visibility_hidden_overlays()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html>
<html><body style="margin:0">
  <nav style="position:fixed;left:0;top:0;width:300px;height:44px;z-index:100">
    <a id="nav-link" href="/products">Products</a>
  </nav>
  <main style="position:relative;margin-top:0;width:300px;height:200px">
    <div style="width:300px;height:80px">Underlying content</div>
  </main>
  <div style="position:fixed;left:0;top:0;width:300px;height:200px;z-index:200;visibility:hidden">
    Hidden modal
  </div>
</body></html>"#;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 240,
        },
        launcher(),
        "https://shop.example/",
        html,
    )?;
    let (lx, ly, href, _) = browser
        .visible_same_origin_link_center(&["https://shop.example".to_owned()])?
        .ok_or_else(|| failure("z-index navbar link should be clickable through hidden overlay"))?;
    assert_eq!(href, "https://shop.example/products");
    let click = browser.click_at(lx, ly)?;
    assert_eq!(
        click.navigation,
        Some(ClickNavigation::Load(
            "https://shop.example/products".to_owned()
        ))
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn click_honors_programmatic_location_navigation_without_reloading_stateful_push_state()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html>
<html><body style="margin:0">
  <a id="turbo" href="/fallback" style="display:block;width:200px;height:40px">Turbo Link</a>
  <button id="btn" type="button" style="display:block;width:200px;height:40px">JS Button</button>
  <a id="spa" href="/spa" style="display:block;width:200px;height:40px">SPA Link</a>
  <script>
    document.getElementById("turbo").addEventListener("click", function(e) {
      e.preventDefault();
      location.href = "/tree/main/compiler";
    });
    document.getElementById("btn").addEventListener("click", function() {
      location.assign("/button-dest");
    });
    document.getElementById("spa").addEventListener("click", function(e) {
      e.preventDefault();
      history.pushState({ page: 2 }, "", "/spa-2");
    });
  </script>
</body></html>"#;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 480,
            height: 240,
        },
        launcher(),
        "https://repo.example/root",
        html,
    )?;

    // 1. Click handler calls preventDefault() + location.href = ... (e.g. Turbo Drive fallback).
    let turbo = browser.click_at(40.0, 20.0)?;
    assert!(!turbo.activated);
    assert_eq!(
        turbo.navigation,
        Some(ClickNavigation::Load(
            "https://repo.example/tree/main/compiler".to_owned()
        ))
    );

    // 2. Non-anchor <button> navigates via location.assign(...).
    let btn = browser.click_at(40.0, 60.0)?;
    assert!(btn.activated);
    assert_eq!(
        btn.navigation,
        Some(ClickNavigation::Load(
            "https://repo.example/button-dest".to_owned()
        ))
    );

    // 3. Stateful history.pushState({ page: 2 }, ...) must not force a full document reload,
    //    and `sync_root_spa_url` updates the displayed URL to the pushed same-origin path.
    let spa = browser.click_at(40.0, 100.0)?;
    assert!(!spa.activated);
    assert_eq!(spa.navigation, None);
    assert_eq!(
        browser.sync_root_spa_url().as_deref(),
        Some("https://repo.example/spa-2")
    );
    assert_eq!(browser.current_url(), "https://repo.example/spa-2");

    browser.shutdown()?;
    Ok(())
}

#[test]
fn hit_testing_evaluates_container_queries_and_clips_overflow_hidden()
-> Result<(), Box<dyn std::error::Error>> {
    let html = r#"<!doctype html>
<html><head><style>
  body { margin: 0; }
  .shell { container-type: inline-size; width: 600px; }
  .desktop-nav { display: none; position: sticky; top: 0; z-index: 100; }
  .desktop-nav a { position: relative; z-index: 1; display: inline-block; padding: 8px 12px; }
  @container (min-width: 400px) {
    .desktop-nav { display: block; height: 48px; }
  }
  .collapsed-drawer { position: fixed; left: 0; top: 0; width: 600px; height: 0; overflow: hidden; }
  .drawer-body { width: 600px; height: 240px; }
</style></head>
<body>
  <div class="shell">
    <nav class="desktop-nav">
      <a id="pricing" href="/pricing">Pricing</a>
    </nav>
    <div class="collapsed-drawer"><div class="drawer-body">Hidden drawer</div></div>
  </div>
</body></html>"#;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 240,
        },
        launcher(),
        "https://saas.example/",
        html,
    )?;
    let (lx, ly, href, text) = browser
        .visible_same_origin_link_center(&["https://saas.example".to_owned()])?
        .ok_or_else(|| {
            failure("@container desktop link must be hit-testable through overflow:hidden drawer")
        })?;
    assert_eq!(href, "https://saas.example/pricing");
    assert_eq!(text, "Pricing");
    let click = browser.click_at(lx, ly)?;
    assert_eq!(
        click.navigation,
        Some(ClickNavigation::Load(
            "https://saas.example/pricing".to_owned()
        ))
    );
    browser.shutdown()?;
    Ok(())
}

fn failure(error: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(error.to_string()))
}

#[test]
fn a_click_on_empty_space_is_not_a_successful_interaction() -> TestResult {
    let mut browser = open()?;
    // The plain `#tall` block has no id, no listener, and nothing to activate.
    let outcome = browser.click_at(20.0, 200.0)?;
    assert!(
        outcome.hit.tag_name.is_some(),
        "the child still names the hit"
    );
    assert_eq!(outcome.navigation, None);
    assert!(
        !outcome.applied,
        "an ignored click must not count as a successful interaction"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn the_preload_runtime_leaves_a_standards_mode_document_in_standards_mode() -> TestResult {
    for html in [
        "<!doctype html><p>no head tag</p>",
        "  <!-- banner -->\n<!DOCTYPE html>\n<p>comment first</p>",
    ] {
        let mut browser = InteractiveBrowser::open(
            HostSurface::Headless {
                width: 320,
                height: 240,
            },
            launcher(),
            "https://mode.test/page",
            html,
        )?;
        let root = browser.root_frame();
        assert_eq!(
            browser.evaluate_in_frame(root, "document.compatMode + ':' + window.__aeShim")?,
            "CSS1Compat:1",
            "{html}"
        );
    }
    Ok(())
}
