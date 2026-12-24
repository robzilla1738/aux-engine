#![forbid(unsafe_code)]

//! Live-loader gate: a plain-HTTP document body larger than the initial
//! flow-control credit (256 KiB) must stream to completion instead of
//! stalling until the navigation budget expires.
//!
//! The reactor stops reading a socket once a load's delivery credit is
//! exhausted (`ae-net` credit-based backpressure), so the document consumer
//! must grant credit back as it drains `LoadEvent::Data`. Before that grant
//! existed, any body over 256 KiB timed out while 256 KiB succeeded.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_page::load::net_loader::{NetworkProfile, fetch_document_with_profile};
use ae_page::net_fetch::NetworkServiceFetchHost;
use ae_runtime::{EventLoop, FetchEvent, FetchHost as _, HostFetchRequest};
use ae_url::Url;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Serves one HTTP/1.1 response of `body_len` HTML bytes on a loopback port.
fn serve_once(
    body_len: usize,
) -> Result<(u16, thread::JoinHandle<()>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let handle = thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut reader = BufReader::new(stream);
        // Drain the request head.
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) if line == "\r\n" => break,
                Ok(_) => {}
            }
        }
        let mut body = Vec::with_capacity(body_len);
        body.extend_from_slice(b"<!doctype html><html><body><p id=\"first\">big</p>");
        while body.len() < body_len.saturating_sub(14) {
            body.extend_from_slice(b"<i>x</i>");
        }
        body.extend_from_slice(b"</body></html>");
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let mut stream = reader.into_inner();
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let _ = stream.write_all(&body);
        let _ = stream.flush();
    });
    Ok((port, handle))
}

#[test]
fn one_mebibyte_plain_http_document_streams_to_completion() -> TestResult {
    let body_len = 1024 * 1024;
    let (port, server) = serve_once(body_len)?;
    let profile = NetworkProfile::new()?;
    let url = format!("http://127.0.0.1:{port}/large.html");
    let fetched = fetch_document_with_profile(&profile, &url, Duration::from_secs(20))
        .map_err(|err| format!("1 MiB localhost document failed: {err:?}"))?;
    assert_eq!(fetched.status, 200);
    assert!(
        fetched.html.len() >= body_len - 64,
        "decoded document lost bytes: {} < {body_len}",
        fetched.html.len()
    );
    server.join().map_err(|_| "server thread panicked")?;
    Ok(())
}

/// Delivers events until `done` says so, returning the body bytes seen.
fn receive(
    host: &mut NetworkServiceFetchHost,
    quiet_for: Duration,
    mut done: impl FnMut(usize, bool) -> bool,
) -> Result<(usize, bool), String> {
    let (mut bytes, mut ended) = (0, false);
    let mut last = Instant::now();
    while !done(bytes, ended) && last.elapsed() < quiet_for {
        for (_, event) in host.poll() {
            last = Instant::now();
            match event {
                FetchEvent::Data(chunk) => bytes += chunk.len(),
                FetchEvent::End => ended = true,
                FetchEvent::Failed(error) => return Err(error),
                FetchEvent::Head(_) => {}
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok((bytes, ended))
}

#[test]
fn a_body_nobody_consumes_stops_at_the_delivery_window() -> TestResult {
    let body_len = 4 * 1024 * 1024;
    let (port, server) = serve_once(body_len)?;
    let url = format!("http://127.0.0.1:{port}/large.html");
    let parsed = Url::parse(&url)?;
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(1), &parsed, &parsed)
        .ok_or("partition")?;
    let agent = UserAgent::chromium_compatible(Platform::Linux, 131);
    let mut host = NetworkServiceFetchHost::with_platform_tls(agent, partition, None)?;
    let id = host.start(&HostFetchRequest {
        url,
        method: "GET".to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
        mode: "cors".to_owned(),
        credentials: "omit".to_owned(),
        redirect: "follow".to_owned(),
    })?;
    let (held, _) = receive(&mut host, Duration::from_millis(500), |_, _| false)?;
    assert!(
        (1..=1024 * 1024).contains(&held),
        "{held} bytes arrived with none consumed"
    );
    // Consuming them lets the rest through.
    host.credit(id, held);
    let mut unpaid = 0;
    let mut total = held;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (bytes, ended) = receive(&mut host, Duration::from_millis(5), |bytes, _| bytes > 0)?;
        unpaid += bytes;
        total += bytes;
        host.credit(id, unpaid);
        unpaid = 0;
        if ended {
            break;
        }
        assert!(Instant::now() < deadline, "stalled after {total} bytes");
    }
    assert!(total >= body_len - 64, "{total} of {body_len} bytes");
    server.join().map_err(|_| "server thread panicked")?;
    Ok(())
}

/// Answers every request, preflights included, with `bytes` of text open to
/// any origin.
fn serve_shared(bytes: usize) -> Result<String, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let origin = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) if line == "\r\n" => break,
                        Ok(_) => {}
                    }
                }
                let mut stream = reader.into_inner();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\
                     access-control-allow-origin: *\r\n\
                     access-control-allow-headers: x-probe\r\n\
                     content-length: {bytes}\r\nconnection: close\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).is_ok() {
                    let _ = stream.write_all(&vec![b'a'; bytes]);
                }
            });
        }
    });
    Ok(origin)
}

#[test]
fn bodies_larger_than_the_delivery_window_reach_scripts() -> TestResult {
    let bytes = 1024 * 1024;
    let (own, other) = (serve_shared(bytes)?, serve_shared(bytes)?);
    let parsed = Url::parse(&own)?;
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(1), &parsed, &parsed)
        .ok_or("partition")?;
    let agent = UserAgent::chromium_compatible(Platform::Linux, 131);
    let host = NetworkServiceFetchHost::with_platform_tls(agent, partition, Some(parsed.origin()))?;
    let mut page = EventLoop::new()?;
    page.window().install_dom()?;
    page.window().set_url_base(&format!("{own}/"))?;
    page.window().install_fetch_host(Box::new(host));
    // The custom header makes the cross-origin fetch ask first.
    page.window().eval(&format!(
        "var seen = []; \
         var read = function(r) {{ return r.text(); }}; \
         var note = function(text) {{ seen.push(text.length); }}; \
         fetch('{own}/a').then(read).then(note); \
         fetch('{other}/b', {{headers: {{'x-probe': '1'}}}}).then(read).then(note); \
         var sync = new XMLHttpRequest(); \
         sync.open('GET', '{own}/c', false); sync.send(); \
         seen.push(sync.responseText.length);"
    ))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let want = format!("{bytes},{bytes},{bytes}");
    while page.window().eval("seen.join()")?.value != want {
        assert!(
            Instant::now() < deadline,
            "read only {}",
            page.window().eval("seen.join()")?.value
        );
        page.pump(512)?;
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}
