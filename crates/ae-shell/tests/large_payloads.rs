#![forbid(unsafe_code)]
//! Large documents and large answers through the live sandboxed renderer.
//!
//! Every page here crosses the kernel/renderer boundary with a payload far
//! above one inline IPC message, in the direction the feature really uses:
//! markup and typed text go down; script results, page text, form bodies,
//! control values and selections come back.

use std::fmt::Write as _;

use ae_embed::sdk::HostSurface;
use ae_shell::{
    ClickNavigation, InteractiveBrowser, ProcessLauncher, clipboard, locate_renderer_binary,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SURFACE: HostSurface = HostSurface::Headless {
    width: 320,
    height: 240,
};

/// Heavy documents each launch browser and renderer processes; running them
/// together oversubscribes small CI runners and can push a single request past
/// the kernel's per-request deadline. Serialize the tests on a shared lock.
static HEAVY_BROWSER: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn heavy_browser() -> std::sync::MutexGuard<'static, ()> {
    HEAVY_BROWSER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn launcher() -> Result<ProcessLauncher, Box<dyn std::error::Error>> {
    Ok(ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?))
}

fn open(html: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    Ok(InteractiveBrowser::open(
        SURFACE,
        launcher()?,
        "https://large.test/page",
        html,
    )?)
}

/// A page whose bulk is an inert data block of `bytes` bytes, as server-rendered
/// applications ship their state.
fn page_with_data(bytes: usize) -> String {
    let mut html = String::with_capacity(bytes + 256);
    html.push_str(
        "<!doctype html><html><head><title>large</title></head><body style=\"margin:0\">\
         <p id=mark>loaded</p><script id=data type=\"application/json\">",
    );
    html.push_str(&"0123456789abcdef".repeat(bytes.div_ceil(16)));
    html.push_str("</script></body></html>");
    html
}

fn assert_page_is_live(browser: &mut InteractiveBrowser, bytes: usize) -> TestResult {
    let root = browser.root_frame();
    let answer = browser.evaluate_in_frame(
        root,
        "document.getElementById('mark').textContent + ':' + \
         document.getElementById('data').textContent.length",
    )?;
    assert_eq!(answer, format!("loaded:{}", bytes.div_ceil(16) * 16));
    Ok(())
}

#[test]
fn documents_of_every_size_open_and_stay_live() -> TestResult {
    let _heavy = heavy_browser();
    for bytes in [60 << 10, 70 << 10, 300 << 10, 2 << 20] {
        let mut browser = open(&page_with_data(bytes))?;
        assert_page_is_live(&mut browser, bytes)?;
    }
    Ok(())
}

#[test]
fn a_fifty_mebibyte_document_opens_and_stays_live() -> TestResult {
    let _heavy = heavy_browser();
    let bytes = 50 << 20;
    let mut browser = open(&page_with_data(bytes))?;
    assert_page_is_live(&mut browser, bytes)
}

#[test]
fn a_large_document_survives_leaving_and_coming_back() -> TestResult {
    let _heavy = heavy_browser();
    let bytes = 400 << 10;
    let mut browser = open(&page_with_data(bytes))?;
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        "document.getElementById('mark').textContent = 'edited'",
    )?;
    browser.navigate_root(
        "https://large.test/next",
        "<!doctype html><p id=mark>next</p>",
    )?;
    let _ = browser.go_back()?;
    let root = browser.root_frame();
    let answer = browser.evaluate_in_frame(
        root,
        "document.getElementById('mark').textContent + ':' + \
         document.getElementById('data').textContent.length",
    )?;
    assert_eq!(answer, format!("edited:{bytes}"));
    Ok(())
}

#[test]
fn script_sources_and_results_have_no_inline_cap() -> TestResult {
    let _heavy = heavy_browser();
    let mut browser = open("<!doctype html><p>eval</p>")?;
    let root = browser.root_frame();
    let result = browser.evaluate_in_frame(root, "'ab'.repeat(3 * 1024 * 1024)")?;
    assert_eq!(result.len(), 6 << 20);
    assert!(result.as_bytes().chunks(2).all(|pair| pair == b"ab"));

    let source = format!("'{}'.length", "x".repeat(2 << 20));
    assert_eq!(
        browser.evaluate_in_frame(root, &source)?,
        (2 << 20).to_string()
    );
    Ok(())
}

#[test]
fn page_text_is_reported_whole() -> TestResult {
    let _heavy = heavy_browser();
    let words = "word ".repeat(40_000);
    let mut browser = open(&format!("<!doctype html><p>{words}</p><p>the end</p>"))?;
    let text = browser.visible_text()?;
    assert!(text.trim_end().ends_with("the end"), "text lost its tail");
    assert!(text.len() >= words.trim_end().len());
    Ok(())
}

#[test]
fn typing_into_a_large_control_keeps_its_whole_value_and_submits_it() -> TestResult {
    let _heavy = heavy_browser();
    let value = "v".repeat(300 << 10);
    let mut browser = open(&format!(
        "<!doctype html><form method=post action=\"/send\">\
         <textarea id=t name=t autofocus>{value}</textarea><button id=b>go</button></form>"
    ))?;
    let _ = browser.tab_next()?;
    let typed = browser.type_into_focused("END")?;
    assert_eq!(typed.len(), value.len() + 3);
    let copied = browser.copy_root_selection_or_control()?;
    assert_eq!(copied.len(), value.len() + 3, "copy lost part of the value");
    let root = browser.root_frame();
    assert_eq!(
        browser.evaluate_in_frame(root, "String(document.getElementById('t').value.length)")?,
        (value.len() + 3).to_string()
    );

    let Some(ClickNavigation::Post { body, .. }) = browser.submit_focused_form()? else {
        return Err("the focused form did not submit".into());
    };
    assert_eq!(body.len(), "t=".len() + value.len() + 3);
    Ok(())
}

#[test]
fn script_cannot_block_or_forge_the_state_a_page_is_left_in() -> TestResult {
    let _heavy = heavy_browser();
    let mut browser = open(
        "<!doctype html><p id=mark>real</p><input id=name>\
         <script>\
         Node.prototype.cloneNode = function(){ throw new Error('no'); };\
         Object.defineProperty(Element.prototype, 'outerHTML', {get(){ return '<p>forged</p>'; }});\
         </script>",
    )?;
    let _ = browser.tab_next()?;
    let _ = browser.type_into_focused("typed")?;
    browser.navigate_root("https://large.test/next", "<!doctype html><p>next</p>")?;
    let (restored, _, _) = browser.go_back()?;
    assert!(restored);
    let root = browser.root_frame();
    assert_eq!(
        browser.evaluate_in_frame(
            root,
            "document.getElementById('mark').textContent + ':' + \
             document.getElementById('name').value + ':' + document.compatMode",
        )?,
        "real:typed:CSS1Compat"
    );
    Ok(())
}

#[test]
fn cutting_more_than_a_few_mebibytes_reaches_the_clipboard_whole() -> TestResult {
    let _heavy = heavy_browser();
    let length = (4 << 20) + 64;
    let mut browser = open("<!doctype html><textarea id=t></textarea>")?;
    let _ = browser.tab_next()?;
    // Hidden, so that no time goes into laying the text out.
    let root = browser.root_frame();
    browser.evaluate_in_frame(
        root,
        &format!(
            "var t = document.getElementById('t'); t.style.display = 'none'; \
             t.value = 'c'.repeat({length})"
        ),
    )?;
    assert!(browser.select_all_in_root()?);
    let cut = browser.cut_in_focused()?;
    assert_eq!(cut.text.len(), length, "the cut returned part of the value");
    // The text has left the page, so the clipboard has to take all of it.
    clipboard::write_isolated_memory(&cut.text)?;
    assert_eq!(clipboard::read_isolated_memory()?.len(), length);
    Ok(())
}

#[test]
fn a_page_with_two_thousand_buttons_opens_and_tabs_to_the_last() -> TestResult {
    let _heavy = heavy_browser();
    let mut html = String::from("<!doctype html><body>");
    for index in 0..2000 {
        write!(html, "<button id=b{index}>b</button>")?;
    }
    let mut browser = open(&html)?;
    let (_, last) = browser.tab_prev()?;
    assert_eq!(last.as_deref(), Some("b1999"));
    Ok(())
}

#[test]
fn a_long_element_id_does_not_block_page_open() -> TestResult {
    let _heavy = heavy_browser();
    let id = "i".repeat(5000);
    let mut browser = open(&format!("<!doctype html><body><button id={id}>b</button>"))?;
    let root = browser.root_frame();
    let (_, focused) = browser.tab_next()?;
    assert_eq!(focused.map(|value| value.len()), Some(4096));
    assert_eq!(
        browser.evaluate_in_frame(root, "document.querySelector('button').id.length")?,
        "5000"
    );
    let tree = browser.stitched_accessibility_tree()?;
    assert!(tree.iter().any(|node| node.name == "b"));
    Ok(())
}

#[test]
fn a_page_with_many_elements_is_reported_to_the_last_one() -> TestResult {
    let _heavy = heavy_browser();
    // More focus stops, accessible nodes and matches than 512, 1024 and 1024.
    let (buttons, items, matches) = (600, 500, 1100);
    let label = "l".repeat(2000);
    let mut html = String::from("<!doctype html><body><p>");
    html.push_str(&"needle ".repeat(matches));
    html.push_str("</p><ul>");
    html.push_str(&"<li>i</li>".repeat(items));
    html.push_str("</ul>");
    for index in 0..buttons {
        write!(html, "<button id=b{index}>b</button>")?;
    }
    write!(html, "<button id=long aria-label=\"{label}\">x</button>")?;
    let mut browser = open(&html)?;

    assert_eq!(browser.find_text_matches("needle")?.len(), matches);
    let tree = browser.stitched_accessibility_tree()?;
    assert!(
        tree.len() > items + buttons && tree.iter().any(|node| node.name == label),
        "the last button is missing or its name was cut: {} nodes",
        tree.len()
    );
    // Backward from the start of the page is the last stop on it.
    let (_, last) = browser.tab_prev()?;
    assert_eq!(last.as_deref(), Some("long"));
    Ok(())
}
