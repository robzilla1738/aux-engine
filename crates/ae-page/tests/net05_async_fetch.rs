#![forbid(unsafe_code)]

//! End-to-end integration tests for `NET-05` asynchronous `fetch()`, streaming
//! `ReadableStream` bodies, `AbortController`, async `XMLHttpRequest`, and
//! `navigator.sendBeacon` backed by [`NetworkServiceFetchHost`].

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ae_base::{SiteKey, StoragePartitionId};
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_page::net_fetch::NetworkServiceFetchHost;
use ae_runtime::{EventLoop, HostFetchRequest, HostFetchResponse};
use ae_url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TestServer {
    origin: String,
    stop: Arc<AtomicBool>,
    chunk2_sent: Arc<AtomicBool>,
    beacon_hits: Arc<AtomicUsize>,
    abort_disconnected: Arc<AtomicBool>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl TestServer {
    fn start() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let chunk2_sent = Arc::new(AtomicBool::new(false));
        let beacon_hits = Arc::new(AtomicUsize::new(0));
        let abort_disconnected = Arc::new(AtomicBool::new(false));

        let stop_bg = Arc::clone(&stop);
        let c2_bg = Arc::clone(&chunk2_sent);
        let bh_bg = Arc::clone(&beacon_hits);
        let ab_bg = Arc::clone(&abort_disconnected);

        thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                let mut accepted = false;
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted = true;
                            let c2 = Arc::clone(&c2_bg);
                            let bh = Arc::clone(&bh_bg);
                            let ab = Arc::clone(&ab_bg);
                            thread::spawn(move || handle_conn(stream, &c2, &bh, &ab));
                        }
                        Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => return,
                    }
                }
                if !accepted {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });

        Ok(Self {
            origin: format!("http://{addr}"),
            stop,
            chunk2_sent,
            beacon_hits,
            abort_disconnected,
        })
    }
}

fn handle_conn(
    mut stream: std::net::TcpStream,
    chunk2_sent: &AtomicBool,
    beacon_hits: &AtomicUsize,
    abort_disconnected: &AtomicBool,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let Ok(n) = stream.read(&mut tmp) else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 128 * 1024 {
            return;
        }
    };
    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let first_line = head_str.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let content_length = head_str
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body_len = buf.len().saturating_sub(header_end);
    while body_len < content_length {
        let Ok(n) = stream.read(&mut tmp) else {
            break;
        };
        if n == 0 {
            break;
        }
        body_len += n;
    }

    if let Some(q) = path.strip_prefix("/delay?") {
        serve_delay(&mut stream, q, abort_disconnected);
        return;
    }

    if path == "/stream" {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(b"8\r\nchunk-1\n\r\n");
        let _ = stream.flush();
        thread::sleep(Duration::from_millis(120));
        chunk2_sent.store(true, Ordering::Release);
        let _ = stream.write_all(b"8\r\nchunk-2\n\r\n0\r\n\r\n");
        let _ = stream.flush();
        return;
    }

    if path == "/xhr-stream" {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(b"first-");
        let _ = stream.flush();
        thread::sleep(Duration::from_millis(60));
        let _ = stream.write_all(b"second");
        let _ = stream.flush();
        return;
    }

    if path == "/beacon" {
        thread::sleep(Duration::from_millis(60));
        beacon_hits.fetch_add(1, Ordering::AcqRel);
        let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        return;
    }

    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
}

fn serve_delay(stream: &mut std::net::TcpStream, query: &str, abort_disconnected: &AtomicBool) {
    let mut ms = 100u64;
    let mut id = "";
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("ms=") {
            ms = v.parse::<u64>().unwrap_or(100);
        } else if let Some(v) = pair.strip_prefix("id=") {
            id = v;
        }
    }
    if id == "abort" {
        let start = Instant::now();
        let _ = stream.set_read_timeout(Some(Duration::from_millis(10)));
        let mut probe = [0u8; 16];
        while start.elapsed() < Duration::from_millis(ms) {
            match stream.read(&mut probe) {
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Ok(0) | Err(_) => {
                    abort_disconnected.store(true, Ordering::Release);
                    return;
                }
                Ok(_) => {}
            }
        }
    } else {
        thread::sleep(Duration::from_millis(ms));
    }
    let body = format!("ok-{id}");
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn setup_loop(origin: &str) -> TestResult<EventLoop> {
    let mut event_loop = EventLoop::new()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_url_base(&format!("{origin}/"))?;
    let parsed = Url::parse(origin)?;
    let site = SiteKey::new("http", "127.0.0.1")?;
    let partition = NetworkPartitionKey::new(
        StoragePartitionId::new(1),
        site.clone(),
        site,
        parsed.origin(),
    );
    let host = NetworkServiceFetchHost::with_platform_tls(
        UserAgent::chromium_compatible(Platform::MacOs, 160),
        partition,
        Some(parsed.origin()),
    )?;
    event_loop.window().install_fetch_host(Box::new(host));
    Ok(event_loop)
}

#[test]
fn twenty_concurrent_100ms_fetches_complete_under_150ms_while_raf_fires() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    let eval_start = Instant::now();
    event_loop.window().eval(&format!(
        "var results = null;
         var rafCount = 0;
         var done = false;
         function tick() {{
           rafCount += 1;
           if (!done) requestAnimationFrame(tick);
         }}
         requestAnimationFrame(tick);
         var ps = [];
         for (var i = 0; i < 20; i++) {{
           ps.push(fetch('{}/delay?ms=100&id=' + i).then(function(r) {{ return r.text(); }}));
         }}
         Promise.all(ps).then(function(arr) {{
           results = arr.join(',');
           done = true;
         }});",
        server.origin
    ))?;
    let pump_start = Instant::now();
    let report = event_loop.pump(512)?;
    let pump_elapsed = pump_start.elapsed();
    let total_elapsed = eval_start.elapsed();
    assert!(!report.exhausted, "pump exhausted: {report:?}");
    let expected = (0..20)
        .map(|i| format!("ok-{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(event_loop.window().eval("results")?.value, expected);
    let raf_count: usize = event_loop.window().eval("rafCount")?.value.parse()?;
    assert!(
        raf_count >= 2,
        "expected rAF to keep firing during concurrent fetches, got {raf_count}"
    );
    assert!(
        pump_elapsed < Duration::from_millis(150),
        "expected 20 x 100ms concurrent fetches in < 150ms, pump={pump_elapsed:?} total={total_elapsed:?}"
    );
    assert!(
        total_elapsed < Duration::from_millis(250),
        "expected eval+pump < 250ms in debug, got {total_elapsed:?}"
    );
    Ok(())
}

#[test]
fn serial_sync_fetch_host_exceeds_single_rtt_negative_control() -> TestResult {
    let mut event_loop = EventLoop::new()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_url_base("http://127.0.0.1/")?;
    event_loop
        .window()
        .set_fetch_handler(|req: &HostFetchRequest| {
            thread::sleep(Duration::from_millis(40));
            Ok(HostFetchResponse {
                url: req.url.clone(),
                status: 200,
                status_text: "OK".to_owned(),
                headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
                body: b"sync".to_vec(),
                redirected: false,
                response_type: None,
            })
        });
    let start = Instant::now();
    event_loop.window().eval(
        "var out = '';
         Promise.all([
           fetch('http://127.0.0.1/1'),
           fetch('http://127.0.0.1/2'),
           fetch('http://127.0.0.1/3'),
           fetch('http://127.0.0.1/4'),
           fetch('http://127.0.0.1/5'),
         ]).then(function(rs) { out = String(rs.length); });",
    )?;
    let _ = event_loop.pump(16)?;
    let elapsed = start.elapsed();
    assert_eq!(event_loop.window().eval("out")?.value, "5");
    assert!(
        elapsed >= Duration::from_millis(180),
        "negative control expected serial sync fetches >= 180ms, got {elapsed:?}"
    );
    Ok(())
}

#[test]
fn streaming_reader_observes_first_chunk_before_second_chunk_arrives() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var log = [];
         var decoder = new TextDecoder();
         fetch('{}/stream').then(function(resp) {{
           var reader = resp.body.getReader();
           function next() {{
             return reader.read().then(function(r) {{
               if (r.done) {{ log.push('done'); return; }}
               log.push(decoder.decode(r.value) + '@' + Math.round(performance.now()));
               return next();
             }});
           }}
           return next();
         }});",
        server.origin
    ))?;

    let mut saw_first_before_second = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let _ = event_loop.window().poll_networking()?;
        let len: usize = event_loop.window().eval("log.length")?.value.parse()?;
        if len >= 1 && !server.chunk2_sent.load(Ordering::Acquire) {
            saw_first_before_second = true;
        }
        if len >= 3 {
            break;
        }
        let _ = event_loop
            .window()
            .wait_for_networking(Duration::from_millis(2));
    }
    let log = event_loop.window().eval("log.join('|')")?.value;
    assert!(
        saw_first_before_second,
        "chunk 1 was not visible to reader.read() before chunk 2 was sent! log={log}"
    );
    assert!(
        log.contains("chunk-1\n@") && log.contains("chunk-2\n@") && log.ends_with("|done"),
        "{log}"
    );
    Ok(())
}

#[test]
fn abort_controller_cancels_in_flight_fetch_and_closes_socket() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var controller = new AbortController();
         var outcome = 'pending';
         fetch('{}/delay?ms=1500&id=abort', {{ signal: controller.signal }})
           .then(function() {{ outcome = 'resolved'; }})
           .catch(function(e) {{ outcome = e && e.name ? e.name : String(e); }});",
        server.origin
    ))?;
    let start = Instant::now();
    // Let the request start on the reactor before aborting.
    let _ = event_loop.window().poll_networking()?;
    thread::sleep(Duration::from_millis(25));
    event_loop.window().eval("controller.abort();")?;
    let _ = event_loop.pump(32)?;
    assert_eq!(event_loop.window().eval("outcome")?.value, "AbortError");
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "aborted fetch waited too long: {:?}",
        start.elapsed()
    );
    let disc_deadline = Instant::now() + Duration::from_millis(400);
    while !server.abort_disconnected.load(Ordering::Acquire) && Instant::now() < disc_deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        server.abort_disconnected.load(Ordering::Acquire),
        "server did not observe socket cancellation after controller.abort()"
    );
    Ok(())
}

#[test]
fn async_xhr_emits_headers_loading_progress_and_done_events() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var states = [];
         var progressCount = 0;
         var text = '';
         var xhr = new XMLHttpRequest();
         xhr.onreadystatechange = function() {{
           states.push(xhr.readyState);
         }};
         xhr.onprogress = function(ev) {{
           if (ev.loaded > 0) progressCount += 1;
         }};
         xhr.onload = function() {{
           text = xhr.responseText;
         }};
         xhr.open('GET', '{}/xhr-stream', true);
         xhr.send();",
        server.origin
    ))?;
    let report = event_loop.pump(256)?;
    assert!(!report.exhausted, "{report:?}");
    let states = event_loop.window().eval("states.join(',')")?.value;
    let progress_count: usize = event_loop.window().eval("progressCount")?.value.parse()?;
    assert_eq!(event_loop.window().eval("text")?.value, "first-second");
    assert!(
        states.contains('2') && states.contains('3') && states.ends_with('4'),
        "{states}"
    );
    assert!(
        progress_count >= 1,
        "expected progress events, got {progress_count}"
    );
    Ok(())
}

#[test]
fn send_beacon_is_non_blocking_and_enforces_keepalive_budget() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    let start = Instant::now();
    event_loop.window().eval(&format!(
        "var b1 = navigator.sendBeacon('{}/beacon', new Uint8Array(40 * 1024));
         var b2 = navigator.sendBeacon('{}/beacon', new Uint8Array(40 * 1024));",
        server.origin, server.origin
    ))?;
    assert!(
        start.elapsed() < Duration::from_millis(40),
        "sendBeacon blocked main thread: {:?}",
        start.elapsed()
    );
    assert_eq!(event_loop.window().eval("b1")?.value, "true");
    assert_eq!(event_loop.window().eval("b2")?.value, "false");
    let report = event_loop.pump(256)?;
    assert!(!report.exhausted, "{report:?}");
    assert_eq!(server.beacon_hits.load(Ordering::Acquire), 1);

    event_loop.window().eval(&format!(
        "var b3 = navigator.sendBeacon('{}/beacon', new Uint8Array(40 * 1024));",
        server.origin
    ))?;
    assert_eq!(event_loop.window().eval("b3")?.value, "true");
    let _ = event_loop.pump(256)?;
    assert_eq!(server.beacon_hits.load(Ordering::Acquire), 2);
    Ok(())
}
