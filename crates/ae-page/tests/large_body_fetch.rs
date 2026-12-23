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
use std::time::Duration;

use ae_page::load::net_loader::{NetworkProfile, fetch_document_with_profile};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Serves one HTTP/1.1 response of `body_len` HTML bytes on a loopback port.
fn serve_once(body_len: usize) -> Result<(u16, thread::JoinHandle<()>), Box<dyn std::error::Error>>
{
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
                Ok(0) => return,
                Ok(_) if line == "\r\n" => break,
                Ok(_) => {}
                Err(_) => return,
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
