//! Deterministic end-to-end verification for Moonshot 02 Node F:
//! - Slow image does NOT block first usable paint and arrives progressively
//! - Delayed `@font-face` does NOT block first paint and swaps in when ready
//! - Script-heavy document preloads classic, `defer`, and ES module graphs off
//!   the window thread while preserving exact `DOMContentLoaded` / `load` order
//! - Concurrent cancel/replace aborts stale work with zero stale updates and
//!   deduplicates repeated subresource URLs

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ae_dom::Document;
use ae_embed::navigation::{NavigationCoordinator, NavigationMethod, NavigationToken};
use ae_embed::sdk::{AllowAllDelegate, Engine, EngineConfig, HostSurface, PartitionSpec};
use ae_shell_headless::net_loader::{NetworkPolicy, SharedSubresourceCache};
use ae_shell_headless::progressive::{
    ProgressiveEvent, ProgressiveNavigation, ProgressiveRequest, ProgressiveResourceKind,
    ResourceInvalidation,
};
use ae_shell_headless::render::{
    LiveRenderCache, RenderOptions, prepare_live_document_scene, render_live_document_view_cached,
};

type TestError = Box<dyn std::error::Error>;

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
    fn start<F>(responder: F) -> Result<Self, TestError>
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
                        let _ = stream.set_nonblocking(false);
                        let resp_fn = Arc::clone(&responder);
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 4096];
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

fn wait_for_event<F>(
    nav: &ProgressiveNavigation,
    timeout: Duration,
    mut predicate: F,
) -> Result<ProgressiveEvent, TestError>
where
    F: FnMut(&ProgressiveEvent) -> bool,
{
    let start = Instant::now();
    while start.elapsed() < timeout {
        while let Some(ev) = nav.try_recv() {
            if predicate(&ev) {
                return Ok(ev);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("timed out waiting for progressive event".into())
}

/// Initializes the process-wide platform TLS verifier before timing a
/// concurrency assertion, so OS trust-store load time is not attributed to the
/// two HTTP fetches under test.
fn warm_tls_config() -> Result<(), TestError> {
    let _ = ae_net::client::HttpClient::new(ae_net::ua::UserAgent::chromium_compatible(
        ae_net::ua::Platform::Linux,
        131,
    ))?;
    Ok(())
}

fn wait_critical(
    nav: &ProgressiveNavigation,
) -> Result<ae_shell_headless::progressive::CriticalDocumentReady, TestError> {
    let ProgressiveEvent::CriticalReady(doc) = wait_for_event(nav, Duration::from_secs(3), |ev| {
        matches!(ev, ProgressiveEvent::CriticalReady(_))
    })?
    else {
        return Err("unexpected event".into());
    };
    Ok(doc)
}

fn wait_resource(
    nav: &ProgressiveNavigation,
) -> Result<ae_shell_headless::progressive::ResourceReadyUpdate, TestError> {
    let ProgressiveEvent::ResourceReady(update) =
        wait_for_event(nav, Duration::from_secs(3), |ev| {
            matches!(ev, ProgressiveEvent::ResourceReady(_))
        })?
    else {
        return Err("unexpected event".into());
    };
    Ok(update)
}

fn pixel_at(img: &ae_raster::Image, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}

#[test]
fn slow_image_does_not_block_first_usable_paint_and_arrives_progressively() -> Result<(), TestError>
{
    let server = ScriptedServer::start(|path| {
        match path {
        "/page" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><head><link rel=\"stylesheet\" href=\"/app.css\"></head>\
                  <body><div id=hero></div><img src=\"/slow.png\" width=16 height=16 style=\"position:absolute;left:24px;top:0;width:16px;height:16px\"></body>",
            ),
        ),
        "/app.css" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/css",
                b"html,body{margin:0;background:#ffffff}#hero{position:absolute;left:0;top:0;width:16px;height:16px;background:#00ff00}",
            ),
        ),
        "/slow.png" => (
            Duration::from_millis(320),
            http_reply(200, "image/png", BLUE_PNG),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    }
    })?;

    let token = NavigationToken {
        tab_id: 1,
        navigation_generation: 1,
        request_id: 1,
    };
    let shared_cache = SharedSubresourceCache::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let started = Instant::now();
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/page"),
        },
        shared_cache.clone(),
        NetworkPolicy::default(),
        Some(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        })),
    );

    // 1. CriticalReady MUST arrive well before the 320ms slow image!
    let critical = wait_critical(&nav)?;
    let critical_elapsed = started.elapsed();
    assert!(
        critical_elapsed < Duration::from_millis(250),
        "CriticalReady blocked on slow image: elapsed {critical_elapsed:?}"
    );
    assert_eq!(critical.pending_subresource_count, 1);

    // 2. First usable paint commits immediately with green CSS box and non-blocking mode.
    let mut doc = Document::new()?;
    doc.set_document_html(&critical.html)?;
    let mut opts = RenderOptions::new(64.0);
    opts.viewport_height = 32.0;
    opts.document_url = Some(critical.final_url.clone());
    opts.subresource_cache = Some(shared_cache.clone());
    opts.non_blocking_subresources = true;

    let mut live_cache = LiveRenderCache::new();
    let first_paint_start = Instant::now();
    let first_frame = render_live_document_view_cached(&doc, &opts, &mut live_cache)?;
    assert!(
        first_paint_start.elapsed() < Duration::from_millis(200),
        "non-blocking first paint must not block on slow image"
    );
    assert_eq!(
        pixel_at(&first_frame.image, 4, 4),
        [0, 255, 0, 255],
        "critical CSS box must paint immediately"
    );
    assert_eq!(
        pixel_at(&first_frame.image, 28, 4),
        [255, 255, 255, 255],
        "slow image should not have painted yet"
    );

    // 3. Wait for delayed image arrival + off-thread decode, invalidate ONLY images, repaint.
    let ready_update = wait_resource(&nav)?;
    assert_eq!(ready_update.token, token);
    assert_eq!(ready_update.kind, ProgressiveResourceKind::Image);
    assert_eq!(ready_update.invalidation, ResourceInvalidation::ImagesOnly);
    let slow_url = server.url("/slow.png");
    assert_eq!(ready_update.resolved_urls, vec![slow_url.clone()]);
    assert!(
        shared_cache.get_decoded_image(&slow_url).is_some(),
        "image must be pre-decoded off the window thread"
    );

    live_cache
        .invalidate_for_resource_arrival(ready_update.invalidation, &ready_update.resolved_urls);
    let second_frame = render_live_document_view_cached(&doc, &opts, &mut live_cache)?;
    assert_eq!(pixel_at(&second_frame.image, 4, 4), [0, 255, 0, 255]);
    assert_eq!(
        pixel_at(&second_frame.image, 28, 4),
        [0, 0, 255, 255],
        "slow blue PNG must paint once ResourceReady arrives"
    );
    assert!(wakes.load(Ordering::Relaxed) >= 2);
    Ok(())
}

#[test]
fn delayed_font_does_not_block_first_paint_and_swaps_in_when_ready() -> Result<(), TestError> {
    let font_bytes = Arc::new(ae_text::builtin_mono_font()?);
    let font_srv = Arc::clone(&font_bytes);
    let server = ScriptedServer::start(move |path| {
        match path {
        "/font-page" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><head><link rel=\"stylesheet\" href=\"/font.css\"></head>\
                  <body><div id=txt>Hello Font</div></body>",
            ),
        ),
        "/font.css" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/css",
                b"@font-face{font-family:\"DelayedFace\";src:url(\"/delayed.ttf\") format(\"truetype\")}\
                  html,body{margin:0;background:#ffffff}#txt{font-family:\"DelayedFace\",sans-serif;font-size:16px;color:#000}",
            ),
        ),
        "/delayed.ttf" => (
            Duration::from_millis(300),
            http_reply(200, "font/ttf", &font_srv),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    }
    })?;

    let token = NavigationToken {
        tab_id: 2,
        navigation_generation: 1,
        request_id: 1,
    };
    let shared_cache = SharedSubresourceCache::new();
    let started = Instant::now();
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/font-page"),
        },
        shared_cache.clone(),
        NetworkPolicy::default(),
        None,
    );

    let critical = wait_critical(&nav)?;
    assert!(
        started.elapsed() < Duration::from_millis(240),
        "CriticalReady must not block on delayed @font-face"
    );
    assert_eq!(critical.pending_subresource_count, 1);

    let mut doc = Document::new()?;
    doc.set_document_html(&critical.html)?;
    let mut opts = RenderOptions::new(160.0);
    opts.viewport_height = 48.0;
    opts.document_url = Some(critical.final_url.clone());
    opts.subresource_cache = Some(shared_cache.clone());
    opts.non_blocking_subresources = true;

    let has_delayed_face = |fonts: &ae_text::FontSet| {
        (0..fonts.len()).any(|i| {
            fonts
                .get(i)
                .is_some_and(|f| f.family().eq_ignore_ascii_case("DelayedFace"))
        })
    };

    let mut live_cache = LiveRenderCache::new();
    let first_scene = prepare_live_document_scene(&doc, &opts, &mut live_cache)?;
    assert!(
        !has_delayed_face(&first_scene.fonts),
        "delayed font is not yet ready at first paint"
    );
    let _first_frame = render_live_document_view_cached(&doc, &opts, &mut live_cache)?;

    let update = wait_resource(&nav)?;
    assert_eq!(update.kind, ProgressiveResourceKind::Font);
    assert_eq!(update.invalidation, ResourceInvalidation::FontsAndLayout);
    assert_eq!(update.resolved_urls, vec![server.url("/delayed.ttf")]);

    live_cache.invalidate_for_resource_arrival(update.invalidation, &update.resolved_urls);
    let second_scene = prepare_live_document_scene(&doc, &opts, &mut live_cache)?;
    assert!(
        has_delayed_face(&second_scene.fonts),
        "delayed font must install cleanly after FontsAndLayout invalidation"
    );
    assert!(second_scene.fonts.len() > first_scene.fonts.len());
    Ok(())
}

#[test]
fn script_heavy_doc_preloads_classic_defer_and_es_modules_in_exact_order() -> Result<(), TestError>
{
    let server = ScriptedServer::start(|path| {
        match path {
        "/scripts" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><html><head>\
                  <script>window.__order = [];\
                    document.addEventListener('DOMContentLoaded', function(){ window.__order.push('dcl'); });\
                    window.addEventListener('load', function(){ window.__order.push('load'); });\
                  </script>\
                  <script src=\"/s1.js\"></script>\
                  <script defer src=\"/s2.js\"></script>\
                  <script type=\"module\" src=\"/app.mjs\"></script>\
                  </head><body>ok</body></html>",
            ),
        ),
        "/s1.js" => (
            Duration::ZERO,
            http_reply(200, "text/javascript", b"window.__order.push('s1');"),
        ),
        "/s2.js" => (
            Duration::ZERO,
            http_reply(200, "text/javascript", b"window.__order.push('s2');"),
        ),
        "/app.mjs" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/javascript",
                b"import { tag } from './dep.mjs';\nwindow.__order.push('app:' + tag);\n",
            ),
        ),
        "/dep.mjs" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/javascript",
                b"window.__order.push('dep');\nexport const tag = 'ok';\n",
            ),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    }
    })?;

    let token = NavigationToken {
        tab_id: 3,
        navigation_generation: 1,
        request_id: 1,
    };
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/scripts"),
        },
        SharedSubresourceCache::new(),
        NetworkPolicy::default(),
        None,
    );
    let critical = wait_critical(&nav)?;

    for expected in ["/s1.js", "/s2.js", "/app.mjs", "/dep.mjs"] {
        assert!(
            critical
                .preloaded_scripts
                .contains_key(&server.url(expected)),
            "expected preloaded script {expected}"
        );
    }

    // Execute scripts 100% from in-memory `preloaded_scripts` (zero network I/O!).
    let seq = run_preloaded_scripts_and_eval(&critical, "window.__order.join(',')")?;
    assert_eq!(seq, "s1,s2,dep,app:ok,dcl,load");
    Ok(())
}

fn run_preloaded_scripts_and_eval(
    critical: &ae_shell_headless::progressive::CriticalDocumentReady,
    expr: &str,
) -> Result<String, TestError> {
    let mut engine = Engine::new(EngineConfig::default())?;
    let partition = engine.partition(PartitionSpec::ephemeral("progressive-scripts"));
    let mut view = partition.create_view(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        Box::new(AllowAllDelegate),
    )?;
    let _ = view.navigate_html(&critical.final_url, &critical.html)?;
    let scripts_for_mod = critical.preloaded_scripts.clone();
    let base_url = ae_url::Url::parse(&critical.final_url)?;
    view.set_module_loader(move |spec| {
        let resolved = base_url
            .join(spec)
            .map_or_else(|_| spec.to_owned(), |u| u.href());
        scripts_for_mod
            .get(&resolved)
            .or_else(|| scripts_for_mod.get(spec))
            .cloned()
            .ok_or_else(|| format!("missing preloaded module {spec}"))
    });
    let scripts_for_classic = critical.preloaded_scripts.clone();
    let base_for_classic = ae_url::Url::parse(&critical.final_url)?;
    let report = view.run_page_scripts(&mut |src| {
        let resolved = base_for_classic
            .join(src)
            .map_or_else(|_| src.to_owned(), |u| u.href());
        scripts_for_classic
            .get(&resolved)
            .or_else(|| scripts_for_classic.get(src))
            .cloned()
    })?;
    assert!(
        report.errors.is_empty(),
        "unexpected script errors: {:?}",
        report.errors
    );
    Ok(view.evaluate(expr)?)
}

#[test]
fn deep_static_module_graph_is_preloaded_without_fallback() -> Result<(), TestError> {
    let depth = 10usize;
    let server = ScriptedServer::start(move |path| match path {
        "/page" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><script type=\"module\" src=\"/m0.js\"></script>",
            ),
        ),
        other => {
            let Ok(index) = other
                .trim_start_matches("/m")
                .trim_end_matches(".js")
                .parse::<usize>()
            else {
                return (Duration::ZERO, http_reply(404, "text/plain", b"404"));
            };
            let body = if index < depth {
                format!("import './m{}.js';", index + 1)
            } else {
                "export const done = true;".to_owned()
            };
            (
                Duration::ZERO,
                http_reply(200, "text/javascript", body.as_bytes()),
            )
        }
    })?;
    let token = NavigationToken {
        tab_id: 6,
        navigation_generation: 1,
        request_id: 1,
    };
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/page"),
        },
        SharedSubresourceCache::new(),
        NetworkPolicy::default(),
        None,
    );
    let critical = wait_critical(&nav)?;
    for index in 0..=depth {
        let url = server.url(&format!("/m{index}.js"));
        assert!(
            critical.preloaded_scripts.contains_key(&url),
            "deep module edge {url} must be preloaded before CriticalReady"
        );
    }
    Ok(())
}

#[test]
fn critical_stylesheet_and_script_fetch_concurrently() -> Result<(), TestError> {
    let server = ScriptedServer::start(|path| match path {
        "/page" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><head>\
                  <link rel=\"stylesheet\" href=\"/slow.css\">\
                  <script src=\"/slow.js\"></script>\
                  </head><body>ok</body>",
            ),
        ),
        "/slow.css" => (
            Duration::from_millis(500),
            http_reply(200, "text/css", b"body{margin:0}"),
        ),
        "/slow.js" => (
            Duration::from_millis(500),
            http_reply(200, "text/javascript", b"window.__slow = 1;"),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    })?;
    let token = NavigationToken {
        tab_id: 7,
        navigation_generation: 1,
        request_id: 1,
    };
    let cache = SharedSubresourceCache::new();
    warm_tls_config()?;
    let started = Instant::now();
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/page"),
        },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );
    let critical = wait_critical(&nav)?;
    let elapsed = started.elapsed();
    assert!(
        critical
            .preloaded_scripts
            .contains_key(&server.url("/slow.js")),
        "critical script must be preloaded"
    );
    assert!(
        cache.contains(&server.url("/slow.css")),
        "critical stylesheet must be cached"
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "independent critical CSS and JS must fetch concurrently, took {elapsed:?}"
    );
    Ok(())
}

#[test]
fn late_enqueued_subresources_fetch_concurrently_and_settle_failures() -> Result<(), TestError> {
    let server = ScriptedServer::start(|path| match path {
        "/page" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><body>ok</body>",
            ),
        ),
        "/late-a.png" | "/late-b.png" => (
            Duration::from_millis(500),
            http_reply(200, "image/png", BLUE_PNG),
        ),
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    })?;
    let token = NavigationToken {
        tab_id: 8,
        navigation_generation: 1,
        request_id: 1,
    };
    let cache = SharedSubresourceCache::new();
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/page"),
        },
        cache.clone(),
        NetworkPolicy::default(),
        None,
    );
    let critical = wait_critical(&nav)?;
    assert_eq!(critical.pending_subresource_count, 0);
    let _ = wait_for_event(&nav, Duration::from_secs(3), |ev| {
        matches!(ev, ProgressiveEvent::AllComplete { .. })
    })?;
    let urls = vec![
        server.url("/late-a.png"),
        server.url("/late-b.png"),
        server.url("/missing.png"),
    ];
    warm_tls_config()?;
    let started = Instant::now();
    let accepted = nav.enqueue_missing(ProgressiveResourceKind::Image, &urls);
    assert_eq!(accepted.len(), 3);
    let deadline = Instant::now() + Duration::from_secs(3);
    while urls.iter().any(|url| !cache.contains(url)) {
        if Instant::now() >= deadline {
            return Err("late subresources did not settle".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "late subresources must fetch concurrently, took {:?}",
        started.elapsed()
    );
    assert!(
        cache
            .get_decoded_image(&server.url("/late-a.png"))
            .is_some()
    );
    assert!(
        cache
            .get_decoded_image(&server.url("/late-b.png"))
            .is_some()
    );
    Ok(())
}

#[test]
fn concurrent_cancel_replace_and_deduplication_reject_stale_work() -> Result<(), TestError> {
    let dup_hits = Arc::new(AtomicUsize::new(0));
    let dup_hits_srv = Arc::clone(&dup_hits);
    let server = ScriptedServer::start(move |path| {
        match path {
        "/slow-a" => (
            Duration::from_millis(350),
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><body><img src=\"/slow-a.png\"></body>",
            ),
        ),
        "/fast-b" => (
            Duration::ZERO,
            http_reply(
                200,
                "text/html; charset=utf-8",
                b"<!doctype html><body><img src=\"/dup.png\"><img src=\"/dup.png\"><img src=\"/dup.png\"></body>",
            ),
        ),
        "/dup.png" => {
            dup_hits_srv.fetch_add(1, Ordering::SeqCst);
            (Duration::ZERO, http_reply(200, "image/png", BLUE_PNG))
        }
        _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
    }
    })?;

    let mut coord = NavigationCoordinator::new(9);
    let tok_a = coord.begin(&server.url("/slow-a"), NavigationMethod::Get)?;
    let nav_a = ProgressiveNavigation::start_with_wake(
        tok_a,
        ProgressiveRequest::Get {
            url: server.url("/slow-a"),
        },
        SharedSubresourceCache::new(),
        NetworkPolicy::default(),
        None,
    );

    // Immediately cancel A and supersede with fast B.
    nav_a.cancel();
    assert!(nav_a.is_cancelled());
    let tok_b = coord.begin(&server.url("/fast-b"), NavigationMethod::Get)?;
    let nav_b = ProgressiveNavigation::start_with_wake(
        tok_b,
        ProgressiveRequest::Get {
            url: server.url("/fast-b"),
        },
        SharedSubresourceCache::new(),
        NetworkPolicy::default(),
        None,
    );

    let crit_b = wait_critical(&nav_b)?;
    assert_eq!(crit_b.token, tok_b);
    assert_eq!(
        crit_b.pending_subresource_count, 1,
        "3 duplicate <img src='/dup.png'> tags must deduplicate to 1 queued fetch"
    );
    let _ = coord.commit(
        tok_b,
        &crit_b.final_url,
        crit_b.status,
        NavigationMethod::Get,
    )?;

    let _ = wait_for_event(&nav_b, Duration::from_secs(3), |ev| {
        matches!(ev, ProgressiveEvent::AllComplete { .. })
    })?;
    assert!(nav_b.is_complete());
    assert_eq!(
        dup_hits.load(Ordering::SeqCst),
        1,
        "duplicate image URL must be fetched exactly once"
    );

    // Even after waiting past slow-a's 350ms delay, cancelled nav_a emitted zero commits/resources.
    thread::sleep(Duration::from_millis(420));
    let late_a: Vec<_> = nav_a
        .drain_events()
        .into_iter()
        .filter(|ev| {
            matches!(
                ev,
                ProgressiveEvent::CriticalReady(_) | ProgressiveEvent::ResourceReady(_)
            )
        })
        .collect();
    assert!(
        late_a.is_empty(),
        "cancelled navigation A must emit zero late ready events: {late_a:?}"
    );
    assert_eq!(coord.history().len(), 1);
    assert_eq!(coord.history()[0].url, server.url("/fast-b"));
    Ok(())
}

#[test]
fn progressive_navigation_does_not_request_policy_blocked_scripts() -> Result<(), TestError> {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let server = ScriptedServer::start(move |path| {
        if let Ok(mut log) = log.lock() {
            log.push(path.to_owned());
        }
        match path {
            "/page" => {
                let body = b"<!doctype html><title>csp</title><head>\
                    <link rel=preload as=script href=\"/blocked-preload.js?secret=1\">\
                    <link rel=modulepreload href=\"/blocked-module.mjs?secret=1\">\
                    <script src=\"/blocked.js?secret=1\"></script>\
                    <script nonce=n0 src=\"/named.js\"></script>\
                    </head><body>ok</body>";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Security-Policy: script-src 'nonce-n0'\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let mut raw = head.into_bytes();
                raw.extend_from_slice(body);
                (Duration::ZERO, raw)
            }
            "/named.js" => (
                Duration::ZERO,
                http_reply(200, "text/javascript", b"globalThis.NAMED = 1;"),
            ),
            _ => (Duration::ZERO, http_reply(404, "text/plain", b"404")),
        }
    })?;
    let token = NavigationToken {
        tab_id: 3,
        navigation_generation: 1,
        request_id: 1,
    };
    let nav = ProgressiveNavigation::start_with_wake(
        token,
        ProgressiveRequest::Get {
            url: server.url("/page"),
        },
        SharedSubresourceCache::new(),
        NetworkPolicy::default(),
        None,
    );
    let critical = wait_critical(&nav)?;
    assert!(
        critical
            .preloaded_scripts
            .contains_key(&server.url("/named.js")),
        "the named script is preloaded"
    );
    let seen = seen.lock().map_err(|_| "seen poisoned")?.clone();
    assert!(seen.iter().any(|path| path == "/named.js"), "{seen:?}");
    assert!(
        !seen.iter().any(|path| path.contains("blocked")),
        "a policy-blocked script was requested: {seen:?}"
    );
    Ok(())
}
