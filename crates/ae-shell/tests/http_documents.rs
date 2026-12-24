#![forbid(unsafe_code)]
//! Documents fetched over HTTP and loaded in the live sandboxed renderer.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use ae_embed::sdk::HostSurface;
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Answers every request on a loopback port with `headers` and `body`.
fn serve(headers: &'static str, body: String) -> Result<String, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let body = Arc::new(body);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let body = Arc::clone(&body);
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
                    "HTTP/1.1 200 OK\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                if stream.write_all(head.as_bytes()).is_ok() {
                    let _ = stream.write_all(body.as_bytes());
                }
            });
        }
    });
    Ok(format!("http://127.0.0.1:{port}/page"))
}

fn load_and_ask(url: &str, question: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?),
        "https://start.test/",
        "<!doctype html><p>start</p>",
    )?;
    browser.navigate_to_url(url)?;
    let root = browser.root_frame();
    Ok(browser.evaluate_in_frame(root, question)?)
}

#[test]
fn a_fifty_mebibyte_document_loads_over_http() -> TestResult {
    let data = "0123456789abcdef".repeat(50 << 16);
    let body = format!(
        "<!doctype html><p id=mark>loaded</p>\
         <script id=data type=\"application/json\">{data}</script>"
    );
    let url = serve("content-type: text/html; charset=utf-8\r\n", body)?;
    assert_eq!(
        load_and_ask(
            &url,
            "document.getElementById('mark').textContent + ':' + \
             document.getElementById('data').textContent.length",
        )?,
        format!("loaded:{}", data.len())
    );
    Ok(())
}
