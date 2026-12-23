//! End-to-end automated verification for Moonshot 02 Node N:
//! - Delayed navigation A followed by fast navigation B (single winning commit, zero late updates)
//! - Offline recovery (unreachable port -> typed failure -> retry succeeds once server returns)
//! - Malformed content (corrupt gzip, invalid HTTP framing, non-HTML MIME, broken HTML5 recovery)
//! - Redirect loops & disallowed redirect schemes (`javascript:` / `file:`)
//! - Failed image on a good page (page commits & paints cleanly with image failure isolated)
//! - Recovery after renderer exit (preserves session history & recovers cleanly)
//! - Non-idempotent `POST` replay protection (never auto-retried on transport error or implicit reload)

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use ae_embed::navigation::{
    ContentFailureKind, NavigationCoordinator, NavigationFailure, NavigationMethod,
    NavigationStage, NetworkFailureKind, RetryConsent, RetryPlan, StaleNavigation,
    redact_url_for_trace,
};
use ae_embed::sdk::{AllowAllDelegate, Engine, EngineConfig, HostSurface, PartitionSpec, WebView};
use ae_shell_headless::net_loader::{fetch_document_navigation, fetch_document_post_navigation};
use ae_shell_headless::render::{RenderOptions, ResourceFailureReason, render_url};

type TestError = Box<dyn std::error::Error>;

struct ScriptedHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ScriptedHttpServer {
    fn start<F>(responder: F) -> Result<Self, TestError>
    where
        F: Fn(&str) -> (Duration, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        Self::from_listener(listener, responder)
    }

    fn from_listener<F>(listener: TcpListener, responder: F) -> Result<Self, TestError>
    where
        F: Fn(&str) -> (Duration, Vec<u8>) + Send + Sync + 'static,
    {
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

impl Drop for ScriptedHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn http_response(status: u16, reason: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut raw = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )
    .into_bytes();
    for (k, v) in headers {
        raw.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    raw.extend_from_slice(b"\r\n");
    raw.extend_from_slice(body);
    raw
}

fn new_headless_view() -> Result<WebView, TestError> {
    let mut engine = Engine::new(EngineConfig::default())?;
    let partition = engine.partition(PartitionSpec::ephemeral("nav-reliability"));
    Ok(partition.create_view(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        Box::new(AllowAllDelegate),
    )?)
}

/// The test server must wait for a request that arrives after its connection. An
/// accepted socket inherits the listener's non-blocking mode on macOS, and without a
/// reset an early read finds nothing and the server answers for the wrong path.
#[test]
fn scripted_server_waits_for_a_late_request() -> Result<(), TestError> {
    let server = ScriptedHttpServer::start(|path| {
        let status = if path == "/late" { 200 } else { 404 };
        (Duration::ZERO, http_response(status, "Scripted", &[], b""))
    })?;
    let mut stream = std::net::TcpStream::connect(server.addr)?;
    thread::sleep(Duration::from_millis(50));
    stream.write_all(b"GET /late HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    assert!(reply.starts_with("HTTP/1.1 200"), "got {reply:?}");
    Ok(())
}

#[test]
fn delayed_navigation_a_followed_by_fast_b_commits_only_b_over_real_http() -> Result<(), TestError>
{
    let server = ScriptedHttpServer::start(|path| match path {
        "/slow-a" => (
            Duration::from_millis(180),
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Page A</title><body>Slow A</body>",
            ),
        ),
        "/fast-b" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Page B</title><body>Fast B</body>",
            ),
        ),
        _ => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/html")], b"404"),
        ),
    })?;

    let mut coord = NavigationCoordinator::new(1);
    coord.set_trace_enabled(true);
    let url_a = server.url("/slow-a");
    let url_b = server.url("/fast-b");

    let token_a = coord.begin(&url_a, NavigationMethod::Get)?;
    let (tx, rx) = mpsc::channel();
    let tx_a = tx.clone();
    let slow_target = url_a.clone();
    thread::spawn(move || {
        let res = fetch_document_navigation(&slow_target, Duration::from_secs(5));
        let _ = tx_a.send((token_a, res));
    });

    // User immediately triggers fast navigation B while A is still in flight.
    let token_b = coord.begin(&url_b, NavigationMethod::Get)?;
    let fast_target = url_b.clone();
    thread::spawn(move || {
        let res = fetch_document_navigation(&fast_target, Duration::from_secs(5));
        let _ = tx.send((token_b, res));
    });

    let mut view = new_headless_view()?;

    let mut wins = 0usize;
    let mut stale_rejections = 0usize;
    for _ in 0..2 {
        let (tok, res) = rx.recv_timeout(Duration::from_secs(5))?;
        let fetched = res?;
        match coord.commit(
            tok,
            &fetched.final_url,
            fetched.status,
            NavigationMethod::Get,
        ) {
            Ok(committed) => {
                wins += 1;
                let _ = view.navigate_html(&committed.final_url, &fetched.html)?;
                let _ = coord.record_first_visible_paint(committed.document_id, 1)?;
            }
            Err(StaleNavigation::Superseded { .. }) => {
                stale_rejections += 1;
            }
            Err(other) => return Err(Box::new(other)),
        }
    }

    assert_eq!(wins, 1, "exactly one winning commit must occur");
    assert_eq!(stale_rejections, 1, "delayed A must be rejected as stale");
    assert_eq!(view.url(), url_b);
    assert!(coord.has_first_visible_paint());
    assert_eq!(coord.history().len(), 1);
    assert_eq!(coord.history()[0].url, url_b);
    Ok(())
}

#[test]
fn offline_failure_recovers_cleanly_via_retry_when_server_comes_online() -> Result<(), TestError> {
    // Grab an unused local port and immediately drop the listener so connect fails cleanly.
    let probe = TcpListener::bind("127.0.0.1:0")?;
    let addr = probe.local_addr()?;
    drop(probe);
    let url = format!("http://127.0.0.1:{}/home", addr.port());

    let mut coord = NavigationCoordinator::new(2);
    let tok1 = coord.begin(&url, NavigationMethod::Get)?;
    let err = fetch_document_navigation(&url, Duration::from_secs(2))
        .err()
        .ok_or("expected offline connection failure")?;
    assert!(matches!(
        err,
        NavigationFailure::Network {
            kind: NetworkFailureKind::OfflineOrUnreachable,
            ..
        }
    ));
    let failed = coord.fail(tok1, err)?;
    assert!(!failed.requires_resubmit_consent);
    assert_eq!(failed.failure.category_str(), "network");

    // Bring the server online on the same address and execute the retry plan.
    let listener = TcpListener::bind(addr)?;
    let _server = ScriptedHttpServer::from_listener(listener, |_| {
        (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Recovered</title><h1>Back Online</h1>",
            ),
        )
    })?;

    let plan = coord
        .plan_retry(RetryConsent::Implicit)
        .ok_or("expected retry plan")?;
    assert_eq!(
        plan,
        RetryPlan::Execute {
            url: url.clone(),
            method: NavigationMethod::Get,
            replaces_error_page: true,
        }
    );

    let tok2 = coord.begin(&url, NavigationMethod::Get)?;
    let fetched = fetch_document_navigation(&url, Duration::from_secs(5))?;
    let committed = coord.commit(
        tok2,
        &fetched.final_url,
        fetched.status,
        NavigationMethod::Get,
    )?;
    assert_eq!(committed.final_url, url);
    assert!(coord.last_failure().is_none());
    assert!(fetched.html.contains("Back Online"));
    Ok(())
}

#[test]
fn malformed_content_surfaces_typed_failures_and_never_panics() -> Result<(), TestError> {
    let server = ScriptedHttpServer::start(|path| match path {
        "/bad-gzip" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("Content-Encoding", "gzip"),
                ],
                b"this is definitely not valid gzip data",
            ),
        ),
        "/bad-http" => (Duration::ZERO, b"NOT_HTTP_GARBAGE\r\n\r\n".to_vec()),
        "/binary" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "application/octet-stream")],
                &[0, 1, 2, 3, 255],
            ),
        ),
        "/http-500" => (
            Duration::ZERO,
            http_response(
                500,
                "Internal Server Error",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><h1>Server Error 500</h1>",
            ),
        ),
        "/broken-html" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<div><p>unclosed<b><i>tags</p></b>\0ok",
            ),
        ),
        _ => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/plain")], b"404"),
        ),
    })?;

    // 1. Corrupt gzip -> typed ContentDecoding failure.
    let bad_gzip = fetch_document_navigation(&server.url("/bad-gzip"), Duration::from_secs(5));
    assert!(matches!(
        bad_gzip,
        Err(NavigationFailure::Content {
            kind: ContentFailureKind::ContentDecoding,
            ..
        })
    ));

    // 2. Malformed HTTP/1.1 framing -> typed Protocol network failure.
    let bad_http = fetch_document_navigation(&server.url("/bad-http"), Duration::from_secs(5));
    assert!(matches!(
        bad_http,
        Err(NavigationFailure::Network {
            kind: NetworkFailureKind::Protocol,
            ..
        })
    ));

    // 3. Non-HTML MIME type -> typed UnsupportedMediaType content failure.
    let binary = fetch_document_navigation(&server.url("/binary"), Duration::from_secs(5));
    assert!(matches!(
        binary,
        Err(NavigationFailure::Content {
            kind: ContentFailureKind::UnsupportedMediaType,
            ..
        })
    ));

    // 4. HTTP 500 with HTML body -> typed HttpErrorStatus carrying decoded error HTML.
    let err_500 = fetch_document_navigation(&server.url("/http-500"), Duration::from_secs(5));
    assert!(matches!(
        err_500,
        Err(NavigationFailure::HttpErrorStatus {
            status: 500,
            error_body_html: Some(ref html),
            ..
        }) if html.contains("Server Error 500")
    ));

    // 5. Malformed HTML5 markup -> recovers and parses cleanly without panic.
    let broken = fetch_document_navigation(&server.url("/broken-html"), Duration::from_secs(5))?;
    let mut view = new_headless_view()?;
    let _ = view.navigate_html(&broken.final_url, &broken.html)?;
    assert_eq!(view.url(), server.url("/broken-html"));
    Ok(())
}

#[test]
fn redirect_loops_and_disallowed_schemes_fail_with_typed_errors_and_chains_trace()
-> Result<(), TestError> {
    let server = ScriptedHttpServer::start(|path| match path {
        "/loop-a" => (
            Duration::ZERO,
            http_response(302, "Found", &[("Location", "/loop-b")], b""),
        ),
        "/loop-b" => (
            Duration::ZERO,
            http_response(302, "Found", &[("Location", "/loop-a")], b""),
        ),
        "/to-js" => (
            Duration::ZERO,
            http_response(302, "Found", &[("Location", "javascript:alert(1)")], b""),
        ),
        "/hop-1" => (
            Duration::ZERO,
            http_response(302, "Found", &[("Location", "/hop-2?secret=1")], b""),
        ),
        "/hop-2?secret=1" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Landed</title><p>ok</p>",
            ),
        ),
        _ => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/plain")], b"404"),
        ),
    })?;

    // 1. Cyclic redirect loop -> typed RedirectLoop failure.
    let loop_res = fetch_document_navigation(&server.url("/loop-a"), Duration::from_secs(5));
    assert!(matches!(
        loop_res,
        Err(NavigationFailure::Network {
            kind: NetworkFailureKind::RedirectLoop,
            ..
        })
    ));

    // 2. Redirect to disallowed `javascript:` scheme -> typed UnsupportedScheme failure.
    let js_res = fetch_document_navigation(&server.url("/to-js"), Duration::from_secs(5));
    assert!(matches!(
        js_res,
        Err(NavigationFailure::Network {
            kind: NetworkFailureKind::UnsupportedScheme,
            ..
        })
    ));

    // 3. Valid redirect records exact hop chain and traces with redacted query.
    let mut coord = NavigationCoordinator::new(4);
    coord.set_trace_enabled(true);
    let tok = coord.begin(&server.url("/hop-1"), NavigationMethod::Get)?;
    let fetched = fetch_document_navigation(&server.url("/hop-1"), Duration::from_secs(5))?;
    assert_eq!(fetched.redirect_chain, vec![server.url("/hop-2?secret=1")]);
    let mut prev = server.url("/hop-1");
    for (i, hop_url) in fetched.redirect_chain.iter().enumerate() {
        let hop = u8::try_from(i + 1).unwrap_or(u8::MAX);
        let _ = coord.accept_stage(
            tok,
            NavigationStage::Redirected {
                from_redacted: redact_url_for_trace(&prev),
                to_redacted: redact_url_for_trace(hop_url),
                hop,
            },
            hop_url,
        )?;
        prev.clone_from(hop_url);
    }
    let _ = coord.commit(
        tok,
        &fetched.final_url,
        fetched.status,
        NavigationMethod::Get,
    )?;
    assert!(coord.trace_events().iter().any(|ev| matches!(
        &ev.stage,
        NavigationStage::Redirected { to_redacted, hop: 1, .. }
            if to_redacted.ends_with("/hop-2?[redacted]")
    )));
    Ok(())
}

#[test]
fn failed_image_on_good_page_isolates_subresource_error_and_still_renders() -> Result<(), TestError>
{
    let server = ScriptedHttpServer::start(|path| {
        match path {
        "/article" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><style>html,body{margin:0}#ok{width:24px;height:24px;background:#00ff00;background-image:url(/missing.png)}</style>\
                  <div id=ok></div><img src=\"/missing.png\" width=10 height=10><img src=\"/corrupt.png\" width=10 height=10>",
            ),
        ),
        "/missing.png" => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/plain")], b"gone"),
        ),
        "/corrupt.png" => (
            Duration::ZERO,
            http_response(200, "OK", &[("Content-Type", "image/png")], b"not-a-png"),
        ),
        _ => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/plain")], b"404"),
        ),
    }
    })?;

    let page = render_url(&server.url("/article"), &RenderOptions::new(64.0))?;
    assert!(page.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoded = ae_codec::decode_png(&page.png)?;
    let width = usize::try_from(decoded.width())?;
    let idx = (4 * width + 4) * 4;
    assert_eq!(
        &decoded.rgba()[idx..idx + 4],
        &[0, 255, 0, 255],
        "good page content must paint cleanly despite failed images"
    );
    assert!(
        page.resource_errors
            .iter()
            .any(|err| matches!(err.reason, ResourceFailureReason::HttpStatus(404)))
    );
    assert!(page.diagnostics.paint.unresolved_images > 0);
    Ok(())
}

#[test]
fn non_idempotent_post_is_never_auto_retried_and_requires_consent() -> Result<(), TestError> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);
    let server = ScriptedHttpServer::start(move |_path| {
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        // Close immediately with empty bytes (EOF) to simulate a dropped connection.
        (Duration::ZERO, Vec::new())
    })?;

    let url = server.url("/submit");
    let mut coord = NavigationCoordinator::new(5);
    let tok = coord.begin(&url, NavigationMethod::Post)?;
    let err = fetch_document_post_navigation(
        &url,
        b"item=book",
        "application/x-www-form-urlencoded",
        Duration::from_secs(5),
    )
    .err()
    .ok_or("expected EOF failure on POST")?;
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "non-idempotent POST must NEVER be auto-retried by HttpClient"
    );

    let failed = coord.fail(tok, err)?;
    assert!(failed.requires_resubmit_consent);
    assert_eq!(
        coord.plan_retry(RetryConsent::Implicit),
        Some(RetryPlan::RequiresResubmitConsent {
            url: url.clone(),
            method: NavigationMethod::Post,
        })
    );
    assert_eq!(
        coord.plan_retry(RetryConsent::ConfirmedResubmit),
        Some(RetryPlan::Execute {
            url,
            method: NavigationMethod::Post,
            replaces_error_page: true,
        })
    );
    Ok(())
}

#[test]
fn renderer_exit_recovery_preserves_history_and_reloads_cleanly() -> Result<(), TestError> {
    let server = ScriptedHttpServer::start(|path| match path {
        "/page-1" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>One</title><p>one</p>",
            ),
        ),
        "/page-2" => (
            Duration::ZERO,
            http_response(
                200,
                "OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<!doctype html><title>Two</title><p>two</p>",
            ),
        ),
        _ => (
            Duration::ZERO,
            http_response(404, "Not Found", &[("Content-Type", "text/plain")], b"404"),
        ),
    })?;

    let mut view = new_headless_view()?;
    let mut coord = NavigationCoordinator::new(6);

    for path in ["/page-1", "/page-2"] {
        let url = server.url(path);
        let tok = coord.begin(&url, NavigationMethod::Get)?;
        let fetched = fetch_document_navigation(&url, Duration::from_secs(5))?;
        let committed = coord.commit(
            tok,
            &fetched.final_url,
            fetched.status,
            NavigationMethod::Get,
        )?;
        let _ = view.navigate_html(&committed.final_url, &fetched.html)?;
    }
    assert_eq!(coord.history().len(), 2);

    // Simulate backing renderer exit & notify view delegate.
    let lost_url = view.url().to_owned();
    view.notify_crash("renderer pid=999 exited unexpectedly");
    let loss = coord.record_renderer_loss(&lost_url, "renderer pid=999 exited unexpectedly");
    assert!(loss.failure.is_renderer_loss());
    assert!(coord.is_in_renderer_loss());
    assert!(coord.can_go_back());
    assert_eq!(coord.history().len(), 2);

    // Spawn a fresh replacement WebView and recover via RetryPlan.
    let RetryPlan::Execute {
        url: recover_url,
        method,
        replaces_error_page: true,
    } = coord
        .plan_retry(RetryConsent::Implicit)
        .ok_or("expected retry plan after renderer loss")?
    else {
        return Err("expected immediate GET retry plan".into());
    };
    let mut replacement = new_headless_view()?;
    let rec_tok = coord.begin(&recover_url, method)?;
    let fetched = fetch_document_navigation(&recover_url, Duration::from_secs(5))?;
    let committed = coord.commit(rec_tok, &fetched.final_url, fetched.status, method)?;
    let _ = replacement.navigate_html(&committed.final_url, &fetched.html)?;
    let _ = coord.record_first_visible_paint(committed.document_id, 2)?;

    assert!(!coord.is_in_renderer_loss());
    assert!(coord.last_failure().is_none());
    assert_eq!(replacement.url(), server.url("/page-2"));
    assert_eq!(
        coord.history().len(),
        2,
        "recovery must preserve history without duplicating"
    );
    assert!(coord.can_go_back());
    Ok(())
}
