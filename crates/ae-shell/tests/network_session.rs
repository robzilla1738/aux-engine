//! Controlled local-origin network and session correctness integration tests
//! for `ae-shell`: redirect chains, compression, chunked streaming, MIME gates,
//! cancellation, transient failure + retry, cookies/storage/cache partitioning,
//! CORS credentials/preflight, CSP, and per-tab cleanup.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use ae_embed::sdk::HostSurface;
use ae_net::security::{
    CorsDecision, CorsMode, SecurityOrigin, cors_response_check, csp_directive_for,
    csp_source_allows, method_requires_preflight, parse_csp,
};
use ae_net::{HeaderName, HeaderValue, Headers};
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};
use ae_shell_headless::net_loader::{fetch_document_with, fetch_script};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn launcher() -> Result<ProcessLauncher, Box<dyn std::error::Error>> {
    Ok(ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?))
}

/// RFC 1952 gzip payload for:
/// `<!doctype html><title>Compressed</title><body><p>Gzip decoded cleanly</p></body>`
const GZIP_HTML: &[u8] = &[
    0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0x25, 0xca, 0xc1, 0x09, 0x80, 0x30,
    0x0c, 0x05, 0xd0, 0x55, 0xe2, 0x04, 0x5d, 0xe0, 0x93, 0x8b, 0x07, 0xe7, 0xd0, 0x26, 0x60, 0x21,
    0x35, 0xc1, 0xe6, 0x52, 0xa7, 0x17, 0xf4, 0xfa, 0x78, 0x58, 0xc4, 0x6b, 0xce, 0x50, 0x3a, 0xb3,
    0x1b, 0x23, 0x5b, 0x9a, 0xf2, 0xea, 0x3d, 0x6e, 0x1d, 0x43, 0x05, 0xe5, 0x17, 0x1c, 0x2e, 0x93,
    0x11, 0xbc, 0x3d, 0x2d, 0x48, 0xb4, 0xba, 0xa8, 0x50, 0x35, 0xdd, 0x2f, 0x9b, 0x28, 0xc1, 0x28,
    0xdf, 0x78, 0x01, 0x16, 0x93, 0x16, 0xd9, 0x50, 0x00, 0x00, 0x00,
];

struct LocalTestServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    flaky_hits: Arc<AtomicUsize>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for LocalTestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_test_route(stream: &mut TcpStream, path: &str, hits: &AtomicUsize) {
    match path {
        "/step1" => {
            let resp = "HTTP/1.1 301 Moved Permanently\r\nLocation: /step2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
        }
        "/step2" => {
            let resp = "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
        }
        "/final" => {
            let body = "<!doctype html><title>Final Hop</title><body><h1>Redirect Chain Complete</h1></body>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "/gzip" => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                GZIP_HTML.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(GZIP_HTML);
        }
        "/chunked" => {
            let c1 = "<!doctype html><title>Streamed</title><body><p>Chunk ";
            let c2 = "one and chunk two</p></body>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{c1}\r\n{:x}\r\n{c2}\r\n0\r\n\r\n",
                c1.len(),
                c2.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "/script.js" => {
            let body = "window.__ok = 42;";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "/bad-mime.js" => {
            let body = "window.__bad = 1;";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        "/flaky" => {
            let attempt = hits.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                let body = "Bad Gateway";
                let resp = format!(
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let body =
                    "<!doctype html><title>Recovered</title><body><p>Retry succeeded</p></body>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
        "/slow" => {
            thread::sleep(Duration::from_millis(600));
            let body = "<!doctype html><body>slow</body>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        _ => {
            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
        }
    }
}

fn spawn_local_test_server() -> Result<LocalTestServer, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let flaky_hits = Arc::new(AtomicUsize::new(0));
    let stop_flag = Arc::clone(&stop);
    let hits = Arc::clone(&flaky_hits);

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0_u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            serve_test_route(&mut stream, path, &hits);
        }
    });

    Ok(LocalTestServer {
        base_url: format!("http://{addr}"),
        stop,
        flaky_hits,
        handle: Some(handle),
    })
}

#[test]
fn local_redirect_chain_compression_chunked_mime_cancel_and_retry() -> TestResult {
    let server = spawn_local_test_server()?;
    let base = &server.base_url;
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher()?,
        "about:blank",
        "<!doctype html><body>init</body>",
    )?;

    // 1. Multi-hop 301 -> 302 -> 200 redirect chain reflects final URL.
    let _ = browser.navigate_to_url(&format!("{base}/step1"))?;
    assert_eq!(browser.current_url(), format!("{base}/final"));
    assert!(browser.visible_text()?.contains("Redirect Chain Complete"));

    // 2. Gzip compression decodes cleanly.
    let _ = browser.navigate_to_url(&format!("{base}/gzip"))?;
    assert!(browser.visible_text()?.contains("Gzip decoded cleanly"));

    // 3. Chunked streaming transfer-encoding decodes cleanly.
    let _ = browser.navigate_to_url(&format!("{base}/chunked"))?;
    assert!(browser.visible_text()?.contains("Chunk one and chunk two"));

    // 4. Script MIME gate accepts JS and refuses nosniff text/plain.
    let ok_js = fetch_script(&format!("{base}/script.js"))?;
    assert_eq!(ok_js, "window.__ok = 42;");
    assert!(
        fetch_script(&format!("{base}/bad-mime.js")).is_err(),
        "text/plain with nosniff must be rejected by script MIME gate"
    );

    // 5. Tight request budget cancels slow response cleanly without hanging.
    assert!(
        fetch_document_with(&format!("{base}/slow"), Duration::from_millis(120)).is_err(),
        "tight budget should cancel slow response"
    );

    // 6. Transient 502 produces honest failure, and subsequent Retry succeeds.
    assert!(browser.navigate_to_url(&format!("{base}/flaky")).is_err());
    let _ = browser.navigate_to_url(&format!("{base}/flaky"))?;
    assert!(server.flaky_hits.load(Ordering::SeqCst) >= 2);
    assert!(browser.visible_text()?.contains("Retry succeeded"));

    browser.shutdown()?;
    Ok(())
}

#[test]
fn cookies_storage_cache_cors_credentials_csp_and_tab_cleanup() -> TestResult {
    // 1. Multi-tab cookie & double-keyed HTTP cache partitioning + per-tab cleanup.
    let mut tab_a = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher()?,
        "https://alpha.example/app",
        "<!doctype html><body>alpha</body>",
    )?;
    let mut tab_b = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher()?,
        "https://beta.example/app",
        "<!doctype html><body>beta</body>",
    )?;
    let iso_a = tab_a.verify_partition_isolation("https://other.test/embed")?;
    assert_eq!(iso_a.root_site_cookies, 1);
    assert_eq!(iso_a.cross_site_visible_root_cookies, 0);
    assert!(iso_a.cross_jar_write_rejected);
    assert!(iso_a.cache_double_keyed);

    // 2. CORS preflight & credentials rules (Fetch §4.9).
    assert!(method_requires_preflight("DELETE"));
    assert!(method_requires_preflight("PUT"));
    assert!(!method_requires_preflight("GET"));

    let origin = SecurityOrigin {
        scheme: "https".to_owned(),
        host: "alpha.example".to_owned(),
        port: None,
    };
    let mut wildcard_headers = Headers::new();
    wildcard_headers.append(
        HeaderName::new("access-control-allow-origin")?,
        HeaderValue::from_str_value("*")?,
    );
    assert_eq!(
        cors_response_check(CorsMode::Cors, &origin, &wildcard_headers, false),
        CorsDecision::Allowed
    );
    assert_eq!(
        cors_response_check(CorsMode::Cors, &origin, &wildcard_headers, true),
        CorsDecision::Denied,
        "wildcard ACAO must be denied when credentials are included"
    );

    let mut cred_headers = Headers::new();
    cred_headers.append(
        HeaderName::new("access-control-allow-origin")?,
        HeaderValue::from_str_value("https://alpha.example")?,
    );
    cred_headers.append(
        HeaderName::new("access-control-allow-credentials")?,
        HeaderValue::from_str_value("true")?,
    );
    assert_eq!(
        cors_response_check(CorsMode::Cors, &origin, &cred_headers, true),
        CorsDecision::Allowed
    );

    // 3. CSP3 directive resolution and host allow-listing.
    let policy = parse_csp("default-src 'self'; script-src 'self' https://cdn.example");
    let script_list =
        csp_directive_for(&policy, "script-src").ok_or("script-src directive missing")?;
    let cdn = SecurityOrigin {
        scheme: "https".to_owned(),
        host: "cdn.example".to_owned(),
        port: None,
    };
    let evil = SecurityOrigin {
        scheme: "https".to_owned(),
        host: "untrusted.test".to_owned(),
        port: None,
    };
    assert!(csp_source_allows(script_list, &origin, &origin, "/app.js"));
    assert!(csp_source_allows(script_list, &origin, &cdn, "/bundle.js"));
    assert!(!csp_source_allows(script_list, &origin, &evil, "/x.js"));

    // 4. Independent per-tab shutdown succeeds cleanly without interfering.
    tab_a.shutdown()?;
    let iso_b = tab_b.verify_partition_isolation("https://alpha.example/app")?;
    assert_eq!(iso_b.cross_site_visible_root_cookies, 0);
    tab_b.shutdown()?;
    Ok(())
}
