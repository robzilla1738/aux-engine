#![forbid(unsafe_code)]

//! End-to-end integration tests for `NET-05` asynchronous `fetch()`, streaming
//! `ReadableStream` bodies, `AbortController`, async `XMLHttpRequest`, and
//! `navigator.sendBeacon` backed by [`NetworkServiceFetchHost`].

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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
    chunk1_read: Arc<AtomicBool>,
    chunk2_sent: Arc<AtomicBool>,
    beacon_hits: Arc<AtomicUsize>,
    abort_disconnected: Arc<AtomicBool>,
    flood_written: Arc<AtomicUsize>,
    delays: Arc<DelayLog>,
}

/// When the last `/delay` request came in and the last answer went out.
#[derive(Default)]
struct DelayLog {
    last_request: Mutex<Option<Instant>>,
    last_response: Mutex<Option<Instant>>,
}

impl DelayLog {
    fn stamp(slot: &Mutex<Option<Instant>>) {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(Instant::now());
        }
    }

    /// How long the server kept the client waiting once every request was in.
    fn held(&self) -> TestResult<Duration> {
        let read = |slot: &Mutex<Option<Instant>>| slot.lock().ok().and_then(|slot| *slot);
        let request = read(&self.last_request).ok_or("no request arrived")?;
        let response = read(&self.last_response).ok_or("no response was sent")?;
        Ok(response.saturating_duration_since(request))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// How long the server waits for the client to do what a test is about
/// before it answers anyway and lets the test fail.
const PATIENCE: Duration = Duration::from_secs(10);

/// Waits until `ready` holds, for at most [`PATIENCE`].
fn wait_until(ready: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + PATIENCE;
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
    true
}

impl TestServer {
    fn start() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let chunk1_read = Arc::new(AtomicBool::new(false));
        let chunk2_sent = Arc::new(AtomicBool::new(false));
        let gathered = Arc::new(AtomicUsize::new(0));
        let beacon_hits = Arc::new(AtomicUsize::new(0));
        let abort_disconnected = Arc::new(AtomicBool::new(false));
        let flood_written = Arc::new(AtomicUsize::new(0));
        let delays = Arc::new(DelayLog::default());

        let stop_bg = Arc::clone(&stop);
        let c1_bg = Arc::clone(&chunk1_read);
        let c2_bg = Arc::clone(&chunk2_sent);
        let ga_bg = gathered;
        let bh_bg = Arc::clone(&beacon_hits);
        let ab_bg = Arc::clone(&abort_disconnected);
        let fw_bg = Arc::clone(&flood_written);
        let de_bg = Arc::clone(&delays);

        thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                let mut accepted = false;
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted = true;
                            let c1 = Arc::clone(&c1_bg);
                            let c2 = Arc::clone(&c2_bg);
                            let ga = Arc::clone(&ga_bg);
                            let bh = Arc::clone(&bh_bg);
                            let ab = Arc::clone(&ab_bg);
                            let fw = Arc::clone(&fw_bg);
                            let de = Arc::clone(&de_bg);
                            thread::spawn(move || {
                                handle_conn(stream, &c1, &c2, &ga, &bh, &ab, &fw, &de);
                            });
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
            chunk1_read,
            chunk2_sent,
            beacon_hits,
            abort_disconnected,
            flood_written,
            delays,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_conn(
    mut stream: std::net::TcpStream,
    chunk1_read: &AtomicBool,
    chunk2_sent: &AtomicBool,
    gathered: &AtomicUsize,
    beacon_hits: &AtomicUsize,
    abort_disconnected: &AtomicBool,
    flood_written: &AtomicUsize,
    delays: &DelayLog,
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
        serve_delay(&mut stream, q, abort_disconnected, delays);
        return;
    }

    if let Some(count) = path
        .strip_prefix("/gather/")
        .and_then(|rest| rest.split('?').next())
    {
        // Nobody is answered before everybody has asked: fetches made one
        // after the other never get here together.
        let count = count.parse().unwrap_or(usize::MAX);
        gathered.fetch_add(1, Ordering::AcqRel);
        let status = if wait_until(|| gathered.load(Ordering::Acquire) >= count) {
            "200 OK"
        } else {
            "504 Gateway Timeout"
        };
        let _ = stream.write_all(
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        );
        return;
    }

    if path == "/stream" {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(b"8\r\nchunk-1\n\r\n");
        let _ = stream.flush();
        wait_until(|| chunk1_read.load(Ordering::Acquire));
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

    if path == "/flood" || path == "/large" {
        serve_flood(&mut stream, path, flood_written);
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

fn serve_flood(stream: &mut std::net::TcpStream, path: &str, flood_written: &AtomicUsize) {
    let total = if path == "/flood" { 16 << 20 } else { 2 << 20 };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let chunk = vec![b'x'; 64 << 10];
    let mut sent = 0usize;
    while sent < total {
        let n = (total - sent).min(chunk.len());
        if stream.write_all(&chunk[..n]).is_err() {
            break;
        }
        sent += n;
        if path == "/flood" {
            flood_written.fetch_add(n, Ordering::AcqRel);
        }
    }
}

fn serve_delay(
    stream: &mut std::net::TcpStream,
    query: &str,
    abort_disconnected: &AtomicBool,
    delays: &DelayLog,
) {
    DelayLog::stamp(&delays.last_request);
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
    // Before the write: once the bytes are out, the engine's time runs.
    DelayLog::stamp(&delays.last_response);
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
fn twenty_fetches_are_in_flight_together() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var statuses = null;
         var ps = [];
         for (var i = 0; i < 20; i++) ps.push(fetch('{}/gather/20?' + i));
         Promise.all(ps).then(function(rs) {{
           statuses = rs.map(function(r) {{ return r.status; }}).join(',');
         }});",
        server.origin
    ))?;
    let report = event_loop.pump(4096)?;
    assert!(!report.exhausted, "pump exhausted: {report:?}");
    assert_eq!(
        event_loop.window().eval("statuses")?.value,
        ["200"; 20].join(",")
    );
    Ok(())
}

/// Twenty 100 ms fetches take the time of one, plus at most 50 ms that the
/// engine adds. The server reports how long it held them, because a sleep of
/// 100 ms takes up to 180 ms on some virtual machines. Fetches made one after
/// the other fail: the server holds only the last one after all have arrived.
/// Every round starts from nothing, and the best one counts: a busy host can
/// only add time, while time that the engine itself spends is in every round.
#[test]
fn twenty_concurrent_100ms_fetches_take_the_time_of_one_while_raf_fires() -> TestResult {
    const ROUNDS: usize = 8;
    let mut rounds = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let round = time_twenty_fetches()?;
        if round.pump < round.held + Duration::from_millis(50)
            && round.total < round.held + Duration::from_millis(150)
        {
            return Ok(());
        }
        rounds.push(round);
    }
    Err(format!(
        "expected 20 concurrent fetches within 50ms of the time the server held them, and within 150ms with their script, in one of {ROUNDS} rounds: {rounds:?}"
    )
    .into())
}

#[derive(Debug)]
struct FetchRound {
    /// How long the server held the requests.
    held: Duration,
    /// How long the event loop took.
    pump: Duration,
    /// The same with the script that started the fetches.
    total: Duration,
}

/// Runs twenty 100 ms fetches beside animation frames.
fn time_twenty_fetches() -> TestResult<FetchRound> {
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
    Ok(FetchRound {
        held: server.delays.held()?,
        pump: pump_elapsed,
        total: total_elapsed,
    })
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
    let deadline = Instant::now() + 2 * PATIENCE;
    while Instant::now() < deadline {
        let _ = event_loop.window().poll_networking()?;
        let len: usize = event_loop.window().eval("log.length")?.value.parse()?;
        if len >= 1 && !server.chunk2_sent.load(Ordering::Acquire) {
            saw_first_before_second = true;
            server.chunk1_read.store(true, Ordering::Release);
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
         fetch('{}/delay?ms=10000&id=abort', {{ signal: controller.signal }})
           .then(function() {{ outcome = 'resolved'; }})
           .catch(function(e) {{ outcome = e && e.name ? e.name : String(e); }});",
        server.origin
    ))?;
    // Let the request start on the reactor before aborting.
    let _ = event_loop.window().poll_networking()?;
    thread::sleep(Duration::from_millis(25));
    let start = Instant::now();
    event_loop.window().eval("controller.abort();")?;
    let _ = event_loop.pump(32)?;
    assert_eq!(event_loop.window().eval("outcome")?.value, "AbortError");
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "aborted fetch waited too long: {:?}",
        start.elapsed()
    );
    let disc_deadline = Instant::now() + PATIENCE / 2;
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

#[test]
fn an_unread_fetch_body_stops_the_producer_at_the_credit_window() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var floodStatus = 0;
         fetch('{}/flood').then(function(r) {{ floodStatus = r.status; }});",
        server.origin
    ))?;
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        let _ = event_loop.window().poll_networking()?;
        if event_loop.window().eval("floodStatus")?.value == "200" {
            break;
        }
        let _ = event_loop
            .window()
            .wait_for_networking(Duration::from_millis(2));
    }
    assert_eq!(event_loop.window().eval("floodStatus")?.value, "200");
    let settle = Instant::now() + Duration::from_millis(200);
    while Instant::now() < settle {
        let _ = event_loop.window().poll_networking()?;
        let _ = event_loop
            .window()
            .wait_for_networking(Duration::from_millis(5));
    }
    let written = server.flood_written.load(Ordering::Acquire);
    assert!(written > 0, "the server sent nothing");
    assert!(
        written < 16 << 20,
        "the server sent all {written} bytes with no reader"
    );
    Ok(())
}

#[test]
fn a_large_streamed_fetch_body_arrives_whole() -> TestResult {
    let server = TestServer::start()?;
    let mut event_loop = setup_loop(&server.origin)?;
    event_loop.window().eval(&format!(
        "var bodyLength = -1;
         var bodyError = '';
         fetch('{}/large').then(function(r) {{ return r.arrayBuffer(); }}).then(
           function(b) {{ bodyLength = b.byteLength; }},
           function(e) {{ bodyError = String(e); }});",
        server.origin
    ))?;
    let deadline = Instant::now() + 2 * PATIENCE;
    while Instant::now() < deadline {
        let _ = event_loop.window().poll_networking()?;
        let done = event_loop.window().eval("bodyLength")?.value != "-1";
        let failed = event_loop.window().eval("bodyError")?.value;
        if done || !failed.is_empty() {
            break;
        }
        let _ = event_loop
            .window()
            .wait_for_networking(Duration::from_millis(2));
    }
    assert_eq!(
        event_loop.window().eval("bodyError")?.value,
        "",
        "large body fetch failed"
    );
    assert_eq!(
        event_loop.window().eval("bodyLength")?.value,
        (2 << 20).to_string()
    );
    Ok(())
}
