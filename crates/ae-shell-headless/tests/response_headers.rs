#![forbid(unsafe_code)]

//! The headless shell's `render` honours what a response says about its
//! document, on the path the embedding runtime shares.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use ae_shell_headless::render::{RenderOptions, render_url};

type Requests = Arc<Mutex<Vec<String>>>;

/// Serves `page` with `headers`, and a script that paints the body red.
fn serve(headers: &'static str, page: &'static str) -> std::io::Result<(u16, Requests)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let requests = Requests::default();
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut sink = [0_u8; 2048];
            let length = stream.read(&mut sink).unwrap_or(0);
            let text = String::from_utf8_lossy(&sink[..length]);
            let path = text.split_whitespace().nth(1).unwrap_or_default();
            if let Ok(mut seen) = seen.lock() {
                seen.push(path.to_owned());
            }
            let (kind, extra, body) = match path {
                "/code.js" => (
                    "text/javascript",
                    "",
                    "document.body.style.background = 'red'",
                ),
                _ => ("text/html", headers, page),
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
    });
    Ok((port, requests))
}

const PAGE: &str = "<!doctype html><body style=\"margin:0;background:white\">\
     <script>document.body.style.background = 'red'</script>\
     <script src=/code.js></script>";

#[test]
fn a_policy_without_script_sources_stops_every_script() -> Result<(), Box<dyn std::error::Error>> {
    let (port, requests) = serve("Content-Security-Policy: script-src 'none'\r\n", PAGE)?;
    let mut options = RenderOptions::new(40.0);
    options.viewport_height = 40.0;
    let page = render_url(&format!("http://127.0.0.1:{port}/"), &options)?;
    let shot = ae_codec::decode_png(&page.png)?;
    assert_eq!(&shot.rgba()[..3], [255, 255, 255], "a blocked script ran");
    let requests = requests.lock().map_err(|_| "poisoned")?;
    assert_eq!(*requests, ["/"], "a blocked script was requested");
    Ok(())
}

#[test]
fn a_download_is_not_rendered() -> Result<(), Box<dyn std::error::Error>> {
    let (port, _) = serve("Content-Disposition: attachment\r\n", PAGE)?;
    let outcome = render_url(
        &format!("http://127.0.0.1:{port}/"),
        &RenderOptions::new(40.0),
    );
    assert!(outcome.is_err());
    Ok(())
}
