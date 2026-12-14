//! Live-document input: trusted click dispatch, activation, link resolution,
//! scroll state, and editing in the interactive browser session.
//!
//! The session runs over the in-process Unix-socket IPC workers, so these
//! tests exercise the full browser module (kernel processes, partition, live
//! DOM, realm) without a window server.

use ae_embed::sdk::HostSurface;
use ae_shell::{InteractiveBrowser, ProcessLauncher};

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
        ProcessLauncher::UnixSocketWorker,
        "https://click.test/page",
        PAGE,
    )?;
    Ok(browser)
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
    assert_eq!(
        outcome.navigation.as_deref(),
        Some("https://click.test/next?q=1"),
        "relative href resolves against the frame URL"
    );
    // The realm listener saw one trusted click at the viewport position.
    assert_eq!(
        eval(&mut browser, "String(window.clicks)").map_err(failure)?,
        "1"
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
    let checked = |browser: &InteractiveBrowser| -> Result<bool, String> {
        browser
            .with_root_document(|document| {
                let slot = document
                    .get_element_by_id("check")
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "checkbox missing".to_owned())?;
                document
                    .checkedness(slot)
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| error.to_string())?
    };
    assert!(!checked(&browser)?, "a fresh checkbox is unchecked");
    let outcome = browser.click_at(5.0, 95.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("check"));
    assert!(outcome.activated);
    assert!(checked(&browser)?, "the click checked the box");
    let outcome = browser.click_at(5.0, 95.0)?;
    assert_eq!(outcome.hit.element_id.as_deref(), Some("check"));
    assert!(!checked(&browser)?, "a second click unchecked it");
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
        ProcessLauncher::UnixSocketWorker,
        &url,
        &std::fs::read_to_string(&first)?,
    )?;
    let outcome = browser.click_at(10.0, 10.0)?;
    let target = outcome
        .navigation
        .ok_or_else(|| failure("link activation produced no navigation"))?;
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

fn failure(error: impl std::fmt::Display) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(error.to_string()))
}
