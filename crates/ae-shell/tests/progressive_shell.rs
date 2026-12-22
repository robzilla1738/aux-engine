#![forbid(unsafe_code)]

//! Moonshot 02 Node F headed-shell integration tests:
//! - Slow `<img>`, delayed `@font-face`, and slow `<script async>` do NOT block
//!   first usable viewport paint on the window thread.
//! - Critical external scripts execute from `preloaded_scripts` via
//!   `InteractiveBrowser::navigate_root_preloaded` with zero window-thread
//!   network blocking.
//! - Interactive input (omnibox typing, page `<input>` typing, scroll, resize)
//!   stays immediately responsive while Phase 2 subresources load off-thread.
//! - Delayed arrivals swap in via
//!   `ViewportRenderer::notify_progressive_resource_arrival` and settle cleanly
//!   on `AllComplete`.
//! - Rapid navigation replacement, cancel, and Back/Forward guarantee zero
//!   stale commits or cross-origin flashes.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ae_embed::navigation::{
    NavigationCoordinator, NavigationMethod, NavigationToken, StaleNavigation,
};
use ae_embed::sdk::HostSurface;
use ae_shell::window_chrome::OmniboxEditState;
use ae_shell::{InteractiveBrowser, ProcessLauncher, ViewportRenderer};
use ae_shell_headless::net_loader::{NetworkPolicy, SharedSubresourceCache};
use ae_shell_headless::progressive::{
    CriticalDocumentReady, ProgressiveEvent, ProgressiveNavigation, ProgressiveRequest,
    ResourceInvalidation,
};
use ae_shell_headless::render::RenderOptions;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// These tests spawn real sandboxed renderer children and assert wall-clock
/// navigation thresholds; running them concurrently on shared CI runners adds
/// scheduler contention unrelated to the engine. Serialize this test binary's
/// cases without changing any engine threshold.
static PROGRESSIVE_SHELL_SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    PROGRESSIVE_SHELL_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Valid 1x1 opaque blue RGBA PNG (`#0000ff`).
const BLUE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x60, 0xf8, 0xff,
    0x1f, 0x00, 0x03, 0x02, 0x01, 0xff, 0xe6, 0x77, 0x0b, 0xae, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct ScriptedServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ScriptedServer {
    fn start<F>(responder: F) -> Result<Self, Box<dyn std::error::Error>>
    where
        F: Fn(&str) -> (Duration, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let responder = Arc::new(responder);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let resp_fn = Arc::clone(&responder);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0_u8; 4096];
                            let mut req = Vec::new();
                            while let Ok(n) = stream.read(&mut buf) {
                                if n == 0 {
                                    break;
                                }
                                req.extend_from_slice(&buf[..n]);
                                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            let head = String::from_utf8_lossy(&req);
                            let path = head
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let (delay, raw) = resp_fn(path);
                            if !delay.is_zero() {
                                thread::sleep(delay);
                            }
                            let _ = stream.write_all(&raw);
                            let _ = stream.flush();
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.addr.port())
    }
}

impl Drop for ScriptedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn http_reply(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut raw = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

/// The real renderer next to the test binary, for tests that read the child.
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

fn open_test_browser() -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    open_test_browser_with(launcher())
}

/// Opens the test browser with an explicit launcher (the in-process stub has no
/// network, so subresource tests that need HTTP stay on it).
fn open_test_browser_with(
    launcher: ProcessLauncher,
) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    Ok(InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 480,
        },
        launcher,
        "about:newtab",
        "<!doctype html><html><body>New Tab</body></html>",
    )?)
}

/// Waits for `CriticalReady`.
///
/// The deadline here is only a hang guard; the claims under test ("critical
/// content arrives before the delayed subresources") are asserted against
/// wall-clock separate from this wait, so a busy machine that needs longer than
/// the old two seconds must not be able to fail them.
fn wait_critical(
    nav: &ProgressiveNavigation,
    timeout: Duration,
) -> Result<CriticalDocumentReady, Box<dyn std::error::Error>> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        while let Some(ev) = nav.try_recv() {
            if let ProgressiveEvent::CriticalReady(ready) = ev {
                return Ok(ready);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("timed out waiting for CriticalReady".into())
}

fn drain_phase2(
    prog: &ProgressiveNavigation,
    token: NavigationToken,
    renderer: &mut ViewportRenderer,
    timeout: Duration,
) -> Result<(bool, bool), Box<dyn std::error::Error>> {
    let mut saw_image = false;
    let mut saw_font = false;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        while let Some(ev) = prog.try_recv() {
            match ev {
                ProgressiveEvent::ResourceReady(update) => {
                    assert_eq!(update.token, token);
                    match update.invalidation {
                        ResourceInvalidation::ImagesOnly => saw_image = true,
                        ResourceInvalidation::FontsAndLayout => saw_font = true,
                        ResourceInvalidation::StylesAndLayout => {}
                    }
                    renderer.notify_progressive_resource_arrival(
                        update.invalidation,
                        &update.resolved_urls,
                    );
                }
                ProgressiveEvent::AllComplete { token: done, .. } => {
                    assert_eq!(done, token);
                    return Ok((saw_image, saw_font));
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("timed out waiting for AllComplete".into())
}

fn render_pixel(
    browser: &InteractiveBrowser,
    renderer: &mut ViewportRenderer,
    url: &str,
    cache: &SharedSubresourceCache,
    size: (f64, f64),
    xy: (u32, u32),
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let mut opts = RenderOptions::new(size.0);
    opts.viewport_height = size.1;
    opts.canvas_covers_viewport = true;
    opts.subresource_cache = Some(cache.clone());
    opts.document_url = Some(url.to_owned());
    opts.non_blocking_subresources = true;
    Ok(
        browser.with_root_document(|doc| -> Result<[u8; 4], String> {
            let frame = renderer.render_document_view_borrowed(doc, &opts)?;
            Ok(frame.image.pixel(xy.0, xy.1).unwrap_or([0, 0, 0, 0]))
        })??,
    )
}

fn commit_get(
    browser: &mut InteractiveBrowser,
    coord: &mut NavigationCoordinator,
    cache: &SharedSubresourceCache,
    url: &str,
) -> Result<NavigationToken, Box<dyn std::error::Error>> {
    let token = coord.begin(url, NavigationMethod::Get)?;
    let prog = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: url.to_owned(),
        },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );
    let ready = wait_critical(&prog, Duration::from_secs(10))?;
    assert_eq!(ready.token, token);
    let _ =
        browser.navigate_root_preloaded(&ready.final_url, &ready.html, &ready.preloaded_scripts)?;
    let _ = coord.commit(token, &ready.final_url, ready.status, NavigationMethod::Get)?;
    Ok(token)
}

type DelayedMediaFixture = (ScriptedServer, ScriptedServer, Arc<(Mutex<bool>, Condvar)>);

fn start_delayed_media_server() -> Result<DelayedMediaFixture, Box<dyn std::error::Error>> {
    // Phase-2 image and font responses wait for an explicit release instead of
    // racing the first-paint assertions on a fixed wall-clock delay. If the
    // engine wrongly blocks on them the commit/first-paint assertions fail;
    // once the test has observed the early white pixel it releases both so the
    // normal background arrival and cache invalidation path runs.
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_hero = Arc::clone(&release);
    let release_font = Arc::clone(&release);
    let tracker = ScriptedServer::start(move |path| match path {
        "/slow-tracker.js" => (
            Duration::from_millis(2500),
            http_reply(200, "application/javascript", b"window.__tracker = 1;"),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;
    let tracker_url = tracker.url("/slow-tracker.js");
    let html = format!(
        r#"<!doctype html><html><head>
  <link rel="stylesheet" href="/base.css">
  <script src="/app.js"></script>
  <script async src="{tracker_url}"></script>
</head><body>
  <div id="banner">Waiting</div>
  <img id="hero" src="/hero.png" width="80" height="80" style="display:block;width:80px;height:80px;">
  <input id="search" type="text" value="">
  <div style="height:1400px;">Long content</div>
</body></html>"#
    )
    .into_bytes();
    let css = br#"@font-face { font-family: "DelayedFace"; src: url("/delayed.ttf"); font-display: swap; }
html, body { margin: 0; padding: 0; background: #ffffff; font-family: "DelayedFace", sans-serif; }
#banner { height: 24px; }"#;
    let app_js = br#"window.__appReady = "yes";"#;

    let app = ScriptedServer::start(move |path| match path {
        "/app.html" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", &html),
        ),
        "/base.css" => (Duration::ZERO, http_reply(200, "text/css", css)),
        "/app.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", app_js),
        ),
        "/hero.png" => {
            wait_for_release(&release_hero);
            (Duration::ZERO, http_reply(200, "image/png", BLUE_PNG))
        }
        "/delayed.ttf" => {
            wait_for_release(&release_font);
            (
                Duration::ZERO,
                http_reply(200, "font/ttf", b"not-a-real-ttf"),
            )
        }
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;
    Ok((app, tracker, release))
}

fn wait_for_release(release: &Arc<(Mutex<bool>, Condvar)>) {
    let (lock, ready) = &**release;
    let guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_guard, _timeout) = ready
        .wait_timeout_while(guard, Duration::from_secs(5), |released| !*released)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
}

fn release_delayed_media(release: &Arc<(Mutex<bool>, Condvar)>) {
    let (lock, ready) = &**release;
    let mut released = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *released = true;
    ready.notify_all();
}

#[test]
fn progressive_shell_paints_early_stays_interactive_and_swaps_delayed_image_and_font() -> TestResult
{
    let _serial = serial();
    let (server, _tracker, release) = start_delayed_media_server()?;
    let mut browser = open_test_browser()?;
    let mut renderer = ViewportRenderer::new();
    let cache = SharedSubresourceCache::new();
    let mut coord = NavigationCoordinator::new(1);

    let url = server.url("/app.html");
    let token = coord.begin(&url, NavigationMethod::Get)?;
    let started = Instant::now();
    let prog = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get { url: url.clone() },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );

    // 1. CriticalReady arrives BEFORE the latched image/font and 2500ms async script.
    let critical = wait_critical(&prog, Duration::from_secs(10))?;
    assert!(
        started.elapsed() < Duration::from_millis(350),
        "CriticalReady took {:?}, blocked on delayed subresources",
        started.elapsed()
    );
    assert!(critical.pending_subresource_count >= 2);

    // 2. Preloaded commit + non-blocking first paint never block on slow async scripts or images.
    let commit_start = Instant::now();
    let _ = browser.navigate_root_preloaded(
        &critical.final_url,
        &critical.html,
        &critical.preloaded_scripts,
    )?;
    let _ = coord.commit(
        token,
        &critical.final_url,
        critical.status,
        NavigationMethod::Get,
    )?;
    assert_eq!(
        browser.evaluate_in_frame(browser.root_frame(), "window.__appReady")?,
        "yes"
    );
    assert!(commit_start.elapsed() < Duration::from_millis(600));
    let before_px = render_pixel(
        &browser,
        &mut renderer,
        &critical.final_url,
        &cache,
        (640.0, 480.0),
        (40, 60),
    )?;
    assert_eq!(before_px, [255, 255, 255, 255]);
    release_delayed_media(&release);

    // 3. Interactive omnibox typing, page typing, scroll, and resize work while Phase 2 runs.
    let mut omnibox = OmniboxEditState::new(&url);
    omnibox.insert_str("#ready");
    assert!(omnibox.text.ends_with("#ready"));
    let (_, focused_id) = browser.tab_next()?;
    assert_eq!(focused_id.as_deref(), Some("search"));
    assert_eq!(browser.type_into_focused("aux")?, "aux");
    browser.scroll_at_with_renderer(&renderer, 100.0, 100.0, 0.0, 80.0)?;
    assert!(browser.frame_scroll(browser.root_frame())?.1 > 0);
    browser.scroll_to(0, 0)?;
    browser.resize_root_frame(640, 500)?;

    // 4. Delayed image & font arrive, invalidate targeted caches, and swap in the blue PNG.
    let (saw_image, saw_font) = drain_phase2(&prog, token, &mut renderer, Duration::from_secs(3))?;
    assert!(saw_image);
    assert!(saw_font);
    assert!(prog.is_complete());
    let after_px = render_pixel(
        &browser,
        &mut renderer,
        &critical.final_url,
        &cache,
        (640.0, 500.0),
        (40, 60),
    )?;
    assert_eq!(after_px, [0, 0, 255, 255]);

    browser.shutdown()?;
    Ok(())
}

#[test]
fn progressive_shell_rapid_replace_cancel_and_back_forward_never_flash_stale_origin() -> TestResult
{
    let _serial = serial();
    let server = ScriptedServer::start(|path| match path {
        "/slow-a" => (
            Duration::from_secs(2),
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<html><body>Slow A</body></html>",
            ),
        ),
        "/fast-b" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<html><body><h1>Fast Page B</h1></body></html>",
            ),
        ),
        "/fast-c" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<html><body><h1>Fast Page C</h1></body></html>",
            ),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    let mut coord = NavigationCoordinator::new(1);

    // Start slow navigation A, then immediately supersede and cancel it with fast B.
    let url_a = server.url("/slow-a");
    let tok_a = coord.begin(&url_a, NavigationMethod::Get)?;
    let prog_a = ProgressiveNavigation::start_with_wake(
        tok_a,
        ProgressiveRequest::Get { url: url_a.clone() },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );
    prog_a.cancel();
    assert!(prog_a.is_cancelled());
    drop(prog_a);

    let url_b = server.url("/fast-b");
    let _tok_b = commit_get(&mut browser, &mut coord, &cache, &url_b)?;
    assert_eq!(browser.current_url(), url_b);
    assert!(browser.visible_text()?.contains("Fast Page B"));

    // Stale token A can never commit or mutate coordinator state.
    assert!(matches!(
        coord.commit(tok_a, &url_a, 200, NavigationMethod::Get),
        Err(StaleNavigation::Superseded { .. })
    ));

    // Navigate to C, then Back -> restores Fast Page B cleanly.
    let url_c = server.url("/fast-c");
    let _tok_c = commit_get(&mut browser, &mut coord, &cache, &url_c)?;
    assert_eq!(browser.current_url(), url_c);

    let _ = browser.go_back()?;
    let back_commit = coord
        .traverse_history(-1)?
        .ok_or("expected Back history entry")?;
    assert_eq!(back_commit.final_url, url_b);
    assert_eq!(browser.current_url(), url_b);
    assert!(browser.visible_text()?.contains("Fast Page B"));

    browser.shutdown()?;
    Ok(())
}

#[test]
fn interactive_shell_spa_link_click_runs_fetch_and_dynamic_chunk_script() -> TestResult {
    let _serial = serial();
    let html = br#"<!doctype html>
<html>
<body style="margin:0;padding:16px;font-family:sans-serif;font-size:16px;">
  <a id="spa-link" href="/versions" style="display:inline-block;padding:8px;">Versions</a>
  <main id="content">Home View</main>
  <script>
    localStorage.setItem("boot", "ok");
    document.getElementById("spa-link").addEventListener("click", function(e) {
      e.preventDefault();
      fetch("/_next/data/versions.json")
        .then(function(r) { return r.json(); })
        .then(function(data) {
          window.__routeData = data;
          var s = document.createElement("script");
          s.src = "/_next/static/chunks/versions.js";
          document.head.appendChild(s);
        });
    });
  </script>
</body>
</html>"#;
    let json = br#"{"title":"React Versions 19.3"}"#;
    let chunk_js = br#"
document.getElementById("content").textContent =
  window.__routeData.title + " (" + localStorage.getItem("boot") + ")";
history.pushState({ route: "versions" }, "", "/versions");
"#;

    let server = ScriptedServer::start(move |path| match path {
        "/" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        "/_next/data/versions.json" => (Duration::ZERO, http_reply(200, "application/json", json)),
        "/_next/static/chunks/versions.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", chunk_js),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let mut renderer = ViewportRenderer::new();
    let cache = SharedSubresourceCache::new();
    let mut coord = NavigationCoordinator::new(1);

    let home_url = server.url("/");
    let _ = commit_get(&mut browser, &mut coord, &cache, &home_url)?;
    let _ = render_pixel(
        &browser,
        &mut renderer,
        &home_url,
        &cache,
        (640.0, 480.0),
        (10, 10),
    )?;

    // Click the SPA <Link> via HitTestScene; preventDefault() keeps navigation=None
    // while fetch() + dynamic chunk <script> update the DOM and call history.pushState.
    let (vx, vy, _, _) = browser
        .visible_link_center_with_renderer(&renderer, "Versions")?
        .ok_or("missing Versions link")?;
    let _ = browser.pointer_down_with_renderer(&renderer, vx, vy, 1)?;
    let up = browser.pointer_up_with_renderer(&renderer, vx, vy)?;
    assert!(
        up.navigation.is_none(),
        "SPA Link preventDefault must suppress full nav"
    );

    let expected_url = server.url("/versions");
    let spa_url = browser.sync_root_spa_url();
    assert_eq!(spa_url.as_deref(), Some(expected_url.as_str()));
    assert!(
        browser.visible_text()?.contains("React Versions 19.3 (ok)"),
        "expected dynamic chunk + fetch + localStorage output, got: {}",
        browser.visible_text()?
    );

    // Verify an HTTP(S) page cannot load a `file://` script into its realm.
    let secret_path =
        std::env::temp_dir().join(format!("ae-shell-no-file-script-{}.js", std::process::id()));
    std::fs::write(&secret_path, b"window.__leakedLocalFile = 'EXFIL';")?;
    let file_url = format!("file://{}", secret_path.display());
    let inject_expr = format!(
        "(function(){{ var s = document.createElement('script'); s.src = {file_url:?}; document.head.appendChild(s); }})()"
    );
    let _ = browser.evaluate_in_frame(browser.root_frame(), &inject_expr)?;
    let _ = browser.tick_scheduled(100, false)?;
    let leaked =
        browser.evaluate_in_frame(browser.root_frame(), "typeof window.__leakedLocalFile")?;
    let _ = std::fs::remove_file(&secret_path);
    assert_eq!(
        leaked, "undefined",
        "HTTP document must never load or execute a file:// script"
    );

    // Back returns cleanly to the home URL.
    let _ = browser.go_back()?;
    assert_eq!(browser.current_url(), home_url);

    browser.shutdown()?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn preloaded_commit_loads_minified_module_imports_and_dcl_scripts_while_skipping_async()
-> TestResult {
    let _serial = serial();
    // Serve the slow `<script async>` tracker on a distinct port (cross-origin)
    // while keeping a same-origin `<script async>` app chunk on the main origin,
    // matching Next.js App Router + third-party tracker behavior.
    let tracker_server = ScriptedServer::start(move |path| match path {
        "/slow-async.js" => (
            Duration::from_millis(5000),
            http_reply(200, "application/javascript", b"window.__slowAsync = 1;"),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;
    let slow_async_url = tracker_server.url("/slow-async.js");
    let html = format!(
        r#"<!doctype html><html><head>
  <script type="module" src="/assets/entry.js"></script>
  <script src="/loader.js"></script>
  <script async src="/same-origin-chunk.js"></script>
  <script async src="{slow_async_url}"></script>
</head><body><div id="out">Pending</div></body></html>"#
    )
    .into_bytes();
    // Minified single-line ES module import (no spaces around `from`) that the
    // Phase 1 heuristic preloader does not pre-collect.
    let entry_js = br#"import{tag}from"./dep.js";window.__modVal=tag;document.getElementById("out").textContent=tag;"#;
    let dep_js = br#"export const tag="from-minified-dep";"#;
    // Dynamically activated script during DOMContentLoaded (Rocket Loader pattern).
    let loader_js = br#"document.addEventListener("DOMContentLoaded",function(){var s=document.createElement("script");s.src="/dyn.js";document.head.appendChild(s);});"#;
    let dyn_js = br#"window.__dynVal="from-dcl-dynamic";"#;
    let same_origin_async_js = br#"window.__sameOriginAsync="loaded";"#;

    let server = ScriptedServer::start(move |path| match path {
        "/app.html" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", &html),
        ),
        "/assets/entry.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", entry_js),
        ),
        "/assets/dep.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", dep_js),
        ),
        "/loader.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", loader_js),
        ),
        "/dyn.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", dyn_js),
        ),
        "/same-origin-chunk.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", same_origin_async_js),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    let mut coord = NavigationCoordinator::new(1);
    let url = server.url("/app.html");
    let token = coord.begin(&url, NavigationMethod::Get)?;

    let started = Instant::now();
    let prog = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get { url },
        cache,
        NetworkPolicy::default(),
        None,
    );
    let ready = wait_critical(&prog, Duration::from_secs(10))?;
    let _ =
        browser.navigate_root_preloaded(&ready.final_url, &ready.html, &ready.preloaded_scripts)?;
    // Keep the same 0.48 ratio between the blocking threshold and the slow
    // tracker delay while scaling both 2x so debug macOS setup jitter cannot
    // dominate the non-blocking proof.
    assert!(
        started.elapsed() < Duration::from_millis(2400),
        "slow cross-origin <script async> must never block CriticalReady or preloaded commit (elapsed={:?})",
        started.elapsed()
    );
    assert!(
        browser
            .script_errors()
            .iter()
            .all(|err| err.contains("slow-async.js")),
        "unexpected non-async script errors: {:?}",
        browser.script_errors()
    );

    let root = browser.root_frame();
    assert_eq!(
        browser.evaluate_in_frame(root, "window.__modVal")?,
        "from-minified-dep"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "window.__dynVal")?,
        "from-dcl-dynamic"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "window.__sameOriginAsync")?,
        "loaded"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "typeof window.__slowAsync")?,
        "undefined",
        "slow cross-origin <script async> must remain skipped during initial progressive commit"
    );

    browser.shutdown()?;
    drop(tracker_server);
    Ok(())
}

#[test]
fn preloaded_commit_prefetches_nested_es_module_graph_in_parallel() -> TestResult {
    let _serial = serial();
    let chunk_count = 12_usize;
    let mut imports = String::new();
    let mut list = String::new();
    for index in 0..chunk_count {
        let _ = write!(imports, "import{{v{index}}}from\"/chunks/c{index}.js\";");
        if index > 0 {
            list.push(',');
        }
        let _ = write!(list, "v{index}");
    }
    let entry_js = format!(
        "{imports}window.__modVals=[{list}].join(',');document.getElementById('out').textContent=window.__modVals;"
    );
    let html = br#"<!doctype html><html><head>
  <script type="module" src="/entry.js"></script>
</head><body><div id="out">Pending</div></body></html>"#;
    let server = ScriptedServer::start(move |path| {
        if path == "/app.html" {
            return (
                Duration::ZERO,
                http_reply(200, "text/html; charset=utf-8", html),
            );
        }
        if path == "/entry.js" {
            return (
                Duration::ZERO,
                http_reply(200, "application/javascript", entry_js.as_bytes()),
            );
        }
        if let Some(rest) = path.strip_prefix("/chunks/c")
            && let Some(index) = rest.strip_suffix(".js")
        {
            return (
                Duration::from_millis(250),
                http_reply(
                    200,
                    "application/javascript",
                    format!("export const v{index}={index};").as_bytes(),
                ),
            );
        }
        (Duration::ZERO, http_reply(404, "text/plain", b"not found"))
    })?;

    let mut browser = open_test_browser()?;
    let url = server.url("/app.html");
    let preloaded = std::collections::HashMap::new();
    let started = Instant::now();
    let _ = browser.navigate_root_preloaded(&url, std::str::from_utf8(html)?, &preloaded)?;
    let elapsed = started.elapsed();
    let root = browser.root_frame();
    let rendered = browser.evaluate_in_frame(root, "document.getElementById('out').textContent")?;
    let expected = (0..chunk_count)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(rendered, expected);
    assert!(
        elapsed < Duration::from_millis(1_800),
        "nested module graph was fetched serially ({elapsed:?}) instead of parallel prefetch"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn preloaded_commit_reuses_progressive_stylesheet_without_refetching() -> TestResult {
    let _serial = serial();
    let style_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let style_hits_srv = Arc::clone(&style_hits);
    let server = ScriptedServer::start(move |path| match path {
        "/app.html" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><html><head>\
                  <link rel=\"stylesheet\" href=\"/style.css\">\
                  <script src=\"/app.js\"></script>\
                  </head><body><div id=\"out\">Styled</div></body></html>",
            ),
        ),
        "/style.css" => {
            style_hits_srv.fetch_add(1, Ordering::SeqCst);
            (
                Duration::ZERO,
                http_reply(200, "text/css", b"body{margin:0}#out{color:#123456}"),
            )
        }
        "/app.js" => (
            Duration::ZERO,
            http_reply(200, "application/javascript", b"window.__appReady = 'yes';"),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;
    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(12);
    let url = server.url("/app.html");
    let token = coord.begin(&url, NavigationMethod::Get)?;
    let prog = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get { url: url.clone() },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );
    let ready = wait_critical(&prog, Duration::from_secs(10))?;
    assert_eq!(style_hits.load(Ordering::SeqCst), 1);
    let _ =
        browser.navigate_root_preloaded(&ready.final_url, &ready.html, &ready.preloaded_scripts)?;
    let _ = coord.commit(token, &ready.final_url, ready.status, NavigationMethod::Get)?;
    assert_eq!(
        style_hits.load(Ordering::SeqCst),
        1,
        "broker commit must reuse the progressive stylesheet cache instead of refetching it"
    );
    assert_eq!(
        browser.evaluate_in_frame(browser.root_frame(), "window.__appReady")?,
        "yes"
    );
    browser.shutdown()?;
    Ok(())
}

#[test]
fn progressive_shell_document_view_exposes_real_viewport_and_prefetched_external_css() -> TestResult
{
    let _serial = serial();
    let html = br#"<!doctype html><html><head>
  <link rel="stylesheet" href="/layout.css">
</head><body>
  <div id="stage"></div>
</body></html>"#;
    let css = b"html, body { margin: 0; padding: 0; } #stage { width: 100%; height: 240px; }";
    let server = ScriptedServer::start(move |path| match path {
        "/app.html" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        "/layout.css" => (Duration::ZERO, http_reply(200, "text/css", css)),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(1);
    let url = server.url("/app.html");
    let _ = commit_get(&mut browser, &mut coord, &cache, &url)?;

    let root = browser.root_frame();
    let dims = browser.evaluate_in_frame(
        root,
        "window.innerWidth + 'x' + window.innerHeight + ':' + Math.round(document.getElementById('stage').getBoundingClientRect().height)",
    )?;
    assert_eq!(
        dims, "640x480:240",
        "DocumentView must expose live surface viewport and prefetched external CSS"
    );

    browser.resize_root_frame(900, 600)?;
    let resized =
        browser.evaluate_in_frame(root, "window.innerWidth + 'x' + window.innerHeight")?;
    assert_eq!(resized, "900x600");

    browser.shutdown()?;
    Ok(())
}

#[test]
fn spa_same_document_back_forward_dispatches_popstate_and_syncs_location() -> TestResult {
    let _serial = serial();
    let html = br#"<!doctype html><html><head><style>
  html, body { margin: 0; padding: 0; font-size: 16px; }
  a { display: inline-block; padding: 12px 20px; }
</style></head><body>
  <a id="nav" href="/versions">Versions</a>
  <div id="route">home</div>
  <script>
    window.__popCount = 0;
    window.addEventListener("popstate", function (ev) {
      window.__popCount += 1;
      document.getElementById("route").textContent =
        location.pathname + ":" + (ev.state ? ev.state.page : "home");
    });
    document.getElementById("nav").addEventListener("click", function (ev) {
      ev.preventDefault();
      history.pushState({ page: "v2" }, "", "/versions");
      document.getElementById("route").textContent = "/versions:v2";
    });
  </script>
</body></html>"#;

    let server = ScriptedServer::start(move |path| match path {
        "/" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let mut renderer = ViewportRenderer::new();
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(1);

    let home_url = server.url("/");
    let _ = commit_get(&mut browser, &mut coord, &cache, &home_url)?;
    let _ = render_pixel(
        &browser,
        &mut renderer,
        &home_url,
        &cache,
        (640.0, 480.0),
        (10, 10),
    )?;

    let (vx, vy, _, _) = browser
        .visible_link_center_with_renderer(&renderer, "Versions")?
        .ok_or("missing Versions link")?;
    let _ = browser.pointer_down_with_renderer(&renderer, vx, vy, 1)?;
    let up = browser.pointer_up_with_renderer(&renderer, vx, vy)?;
    assert!(up.navigation.is_none());

    let versions_url = server.url("/versions");
    assert_eq!(
        browser.sync_root_spa_url().as_deref(),
        Some(versions_url.as_str())
    );
    assert!(browser.visible_text()?.contains("/versions:v2"));

    // Same-document Back must synchronize `window.location`, dispatch `popstate`,
    // and never snap back to `/versions` on the next `sync_root_spa_url()` poll.
    let _ = browser.go_back()?;
    assert_eq!(browser.current_url(), home_url);
    assert_eq!(browser.sync_root_spa_url(), None);
    let root = browser.root_frame();
    assert_eq!(browser.evaluate_in_frame(root, "location.pathname")?, "/");
    assert_eq!(
        browser.evaluate_in_frame(root, "String(window.__popCount)")?,
        "1"
    );
    assert!(browser.visible_text()?.contains("/:home"));

    // Forward returns to `/versions` and dispatches `popstate` with stored state.
    let _ = browser.go_forward()?;
    assert_eq!(browser.current_url(), versions_url);
    assert_eq!(browser.sync_root_spa_url(), None);
    assert_eq!(
        browser.evaluate_in_frame(root, "location.pathname")?,
        "/versions"
    );
    assert_eq!(
        browser.evaluate_in_frame(root, "String(window.__popCount)")?,
        "2"
    );
    assert!(browser.visible_text()?.contains("/versions:v2"));

    browser.shutdown()?;
    Ok(())
}

#[test]
fn throwing_click_listener_never_aborts_interaction_and_allows_default_activation() -> TestResult {
    let _serial = serial();
    let html = br#"<!doctype html><html><head><style>
  html, body { margin: 0; padding: 0; }
  a { display: inline-block; padding: 12px 20px; }
</style></head><body>
  <a id="go" href="/next">Next Page</a>
  <script>
    document.getElementById("go").addEventListener("click", function () {
      throw new Error("boom-in-click");
    });
  </script>
</body></html>"#;

    let server = ScriptedServer::start(move |path| match path {
        "/" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let mut renderer = ViewportRenderer::new();
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(1);

    let home_url = server.url("/");
    let _ = commit_get(&mut browser, &mut coord, &cache, &home_url)?;
    let _ = render_pixel(
        &browser,
        &mut renderer,
        &home_url,
        &cache,
        (640.0, 480.0),
        (10, 10),
    )?;

    let (vx, vy, _, _) = browser
        .visible_link_center_with_renderer(&renderer, "Next Page")?
        .ok_or("missing Next Page link")?;
    let _ = browser.pointer_down_with_renderer(&renderer, vx, vy, 1)?;
    let up = browser.pointer_up_with_renderer(&renderer, vx, vy)?;
    assert!(
        matches!(
            up.navigation,
            Some(ae_shell::ClickNavigation::Load(ref target)) if target.ends_with("/next")
        ),
        "throwing click listener must still allow default link navigation, got {:?}",
        up.navigation
    );

    browser.shutdown()?;
    Ok(())
}

#[test]
fn reset_initial_history_removes_placeholder_about_newtab_entry() -> TestResult {
    let _serial = serial();
    let html = b"<!doctype html><html><body><h1>Loaded</h1></body></html>";
    let server = ScriptedServer::start(move |path| match path {
        "/article" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(1);

    let url = server.url("/article");
    let _ = commit_get(&mut browser, &mut coord, &cache, &url)?;
    assert!(browser.history().can_go_back());

    browser.reset_initial_history_to_current()?;
    assert!(!browser.history().can_go_back());
    assert_eq!(browser.current_url(), url);

    browser.shutdown()?;
    Ok(())
}

#[test]
fn async_location_navigation_surfaces_pending_load_and_blocks_cross_scheme_file_and_about()
-> TestResult {
    let _serial = serial();
    let html = br#"<!doctype html><html><body><p>Start</p><script>
      setTimeout(function () {
        window.location.href = "/hard-dest";
      }, 0);
    </script></body></html>"#;
    let server = ScriptedServer::start(move |path| match path {
        "/" => (
            Duration::ZERO,
            http_reply(200, "text/html; charset=utf-8", html),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"not found")),
    })?;

    let mut browser = open_test_browser()?;
    let cache = SharedSubresourceCache::new();
    browser.set_subresource_cache(cache.clone());
    let mut coord = NavigationCoordinator::new(1);
    let home = server.url("/");
    let _ = commit_get(&mut browser, &mut coord, &cache, &home)?;

    // Timer-driven `location.href = "/hard-dest"` must surface as a Load navigation.
    let _ = browser.tick_scheduled(50, false)?;
    let expected = server.url("/hard-dest");
    assert_eq!(
        browser.take_root_pending_navigation(),
        Some(ae_shell::ClickNavigation::Load(expected))
    );

    // Cross-scheme `file:` and `about:` redirects from an HTTP page must be refused.
    let root = browser.root_frame();
    let _ = browser.evaluate_in_frame(root, "location.href = 'file:///etc/hosts'");
    assert_eq!(
        browser.take_root_pending_navigation(),
        None,
        "HTTP document must never redirect to file://"
    );
    let _ = browser.evaluate_in_frame(root, "location.assign('about:aux')");
    assert_eq!(
        browser.take_root_pending_navigation(),
        None,
        "HTTP document must never redirect to about:"
    );

    browser.shutdown()?;
    Ok(())
}
