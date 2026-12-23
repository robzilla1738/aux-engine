//! A local HTTP document with external CSS, a classic script, an image, and a
//! webfont, rendered through [`render_url`] and the `render` command.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ae_shell_headless::render::{RenderError, RenderOptions, SharedSubresourceCache, render_url};

type TestError = Box<dyn std::error::Error>;

const BLUE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x60, 0xf8, 0xff,
    0x1f, 0x00, 0x03, 0x02, 0x01, 0xff, 0xe6, 0x77, 0x0b, 0xae, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

const PAGE: &str = "<!doctype html><html><head>\
<link rel=stylesheet href=\"style.css\">\
</head><body>\
<div id=css></div><div id=js></div><div id=pic></div>\
<img src=\"pixel.png\" alt=\"\"><div id=word>A</div>\
<script src=\"mark.js\"></script>\
</body></html>";

const STYLES: &str = "html,body{margin:0;width:40px;height:32px}\
#css{position:absolute;left:0;top:0;width:8px;height:8px;background:#00ff00}\
#js{position:absolute;left:8px;top:0;width:8px;height:8px}\
#pic{position:absolute;left:16px;top:0;width:8px;height:8px;background-image:url(pixel.png)}\
@font-face{font-family:\"Fixture Face\";src:url(\"face.ttf\") format(\"truetype\")}\
#word{position:absolute;left:0;top:12px;font-family:\"Fixture Face\";font-size:12px;color:#000}";

const SCRIPT: &str = "window.onload=function(){\
document.getElementById('js').style.backgroundColor='#ff0000';};";

#[test]
fn script_fetch_preserves_http_errors_and_checks_redirects() -> Result<(), TestError> {
    let other = Site::start(HashMap::new())?;
    let html = br#"<!doctype html><style>body{margin:0}div{width:16px;height:16px}</style>
        <div id="result"></div><script>
        fetch('/start').then(function(response) {
            if (response.status !== 418 || !response.redirected ||
                response.headers.get('content-type') !== 'text/plain') return;
            return response.text().then(function(text) {
                if (text !== 'teapot') return;
                return fetch('/away').catch(function() {
                    document.getElementById('result').style.backgroundColor = 'lime';
                });
            });
        });
        </script>"#;
    let site = Site::start(HashMap::from([
        ("/".to_owned(), reply(200, "text/html", html)),
        ("/start".to_owned(), redirect("/final")),
        ("/final".to_owned(), reply(418, "text/plain", b"teapot")),
        ("/away".to_owned(), redirect(&other.url("/"))),
    ]))?;
    let page = render_url(&site.url("/"), &RenderOptions::new(40.0))?;
    assert_eq!(
        decode(&page.png)?.pixel(2, 2),
        [0, 255, 0, 255],
        "{:?}",
        page.diagnostics
    );
    Ok(())
}

#[test]
fn external_page_paints_css_script_image_and_font() -> Result<(), TestError> {
    let image = ae_codec::decode_png(BLUE_PNG)?;
    assert_eq!(image.rgba(), [0, 0, 255, 255]);
    let font = ae_text::builtin_mono_font()?;
    let site = site_with_page(&font)?;
    let url = site.url("/nested/go");
    let first = render_url(&url, &RenderOptions::new(40.0))?;
    let second = render_url(&url, &RenderOptions::new(40.0))?;
    assert_eq!(first.png, second.png);
    assert_loaded(&first);
    let decoded = decode(&first.png)?;
    assert_eq!((decoded.width, decoded.height), (40, 32));
    assert_eq!(decoded.pixel(2, 2), [0, 255, 0, 255], "external css");
    assert_eq!(decoded.pixel(10, 2), [255, 0, 0, 255], "script onload");
    assert_eq!(decoded.pixel(18, 2), [0, 0, 255, 255], "background image");
    // The 1 px image stands on the baseline: the ascent of the 16 px font is a
    // whole 13 px.
    assert_eq!(decoded.pixel(0, 12), [0, 0, 255, 255], "inline image");
    assert!(first.diagnostics.paint.image_items > 0);
    assert_golden(&first.png)?;
    let cli = render_cli(&url)?;
    assert_eq!(cli, first.png);
    Ok(())
}

#[test]
fn failed_subresources_are_recorded_and_not_painted() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/bad.html".to_owned(),
        reply(200, "text/html", b"<style>html,body{margin:0}#ok{width:8px;height:8px;background:#00ff00}</style><link rel=stylesheet href=\"missing.css\"><div id=ok style=\"background-image:url(gone.png)\"></div><script src=\"ftp://example.com/script.js\"></script>"),
    );
    files.insert("/gone.png".to_owned(), reply(404, "text/plain", b"missing"));
    let site = Site::start(files)?;
    let page = render_url(&site.url("/bad.html"), &RenderOptions::new(40.0))?;
    assert!(page.resource_errors.iter().any(|error| matches!(
        error.reason,
        ae_shell_headless::render::ResourceFailureReason::HttpStatus(404)
    )));
    assert!(page.resource_errors.iter().any(|error| matches!(
        error.reason,
        ae_shell_headless::render::ResourceFailureReason::UnsupportedScheme(_)
    )));
    assert!(page.diagnostics.paint.unresolved_images > 0);
    assert_eq!(decode(&page.png)?.pixel(2, 2), [0, 255, 0, 255]);
    Ok(())
}

#[test]
fn document_errors_fail_the_render() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert("/plain".to_owned(), reply(200, "text/plain", b"hello"));
    files.insert("/missing".to_owned(), reply(404, "text/html", b"nope"));
    let site = Site::start(files)?;
    assert!(matches!(
        render_url("ftp://example.com/x", &RenderOptions::new(40.0)),
        Err(RenderError::Network(
            ae_shell_headless::render::NetworkError::UnsupportedScheme(_)
        ))
    ));
    assert!(matches!(
        render_url(&site.url("/plain"), &RenderOptions::new(40.0)),
        Err(RenderError::Network(
            ae_shell_headless::render::NetworkError::ContentType { .. }
        ))
    ));
    assert!(matches!(
        render_url(&site.url("/missing"), &RenderOptions::new(40.0)),
        Err(RenderError::Network(
            ae_shell_headless::render::NetworkError::Status { status: 404, .. }
        ))
    ));
    Ok(())
}

#[test]
fn example_domain_renders_a_png() -> Result<(), TestError> {
    // The only live-network case here. `rustls-platform-verifier` reaches
    // `SecPolicyCreateSSL`, whose first call in a process runs a Security.framework
    // `dispatch_once` initializer; on a libtest worker thread that takes tens of
    // seconds (the CLI, on the main thread, takes under a second). The document
    // budget is raised for this case instead of hiding the cost behind a skip.
    let mut options = RenderOptions::new(800.0);
    options.network.document_timeout = std::time::Duration::from_secs(120);
    let page = render_url("https://example.com/", &options)?;
    assert!(page.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(page.width > 0 && page.height > 0);
    assert!(page.diagnostics.glyph_runs > 0);
    Ok(())
}

fn assert_loaded(page: &ae_shell_headless::render::RenderedPage) {
    assert_eq!(page.diagnostics.scripts_executed, 1);
    assert_eq!(page.diagnostics.script_errors, 0);
    assert!(page.diagnostics.stylesheets >= 1);
    assert_eq!(page.diagnostics.font_faces_installed, 1);
    assert_eq!(page.diagnostics.resource_failures, 0);
    assert_eq!(page.resource_errors.len(), 0);
    assert_eq!(page.diagnostics.paint.unresolved_images, 0);
}

fn assert_golden(png: &[u8]) -> Result<(), TestError> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/network-page.png");
    if std::env::var_os("AE_WRITE_NETWORK_GOLDEN").is_some() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, png)?;
    }
    let golden = std::fs::read(&path).map_err(|error| {
        format!(
            "cannot read golden {}: {error}; rerun with AE_WRITE_NETWORK_GOLDEN=1 after the probes pass",
            path.display()
        )
    })?;
    assert_eq!(
        png, golden,
        "network page PNG differs from the committed golden"
    );
    Ok(())
}

fn render_cli(url: &str) -> Result<Vec<u8>, TestError> {
    let output = std::env::temp_dir().join(format!("ae-net-page-{}.png", std::process::id()));
    let binary = env!("CARGO_BIN_EXE_ae-shell-headless");
    let status = Command::new(binary)
        .args([
            "render",
            "--builtin-fonts",
            url,
            &output.to_string_lossy(),
            "--width",
            "40",
        ])
        .status()?;
    assert!(status.success(), "render command failed: {status}");
    let bytes = std::fs::read(&output)?;
    let _ = std::fs::remove_file(&output);
    Ok(bytes)
}

fn site_with_page(font: &[u8]) -> Result<Site, TestError> {
    let mut files = HashMap::new();
    files.insert("/nested/go".to_owned(), redirect("/nested/dir/index.html"));
    files.insert(
        "/nested/dir/index.html".to_owned(),
        reply(200, "text/html; charset=utf-8", PAGE.as_bytes()),
    );
    files.insert(
        "/nested/dir/style.css".to_owned(),
        reply(200, "text/css", STYLES.as_bytes()),
    );
    files.insert(
        "/nested/dir/mark.js".to_owned(),
        reply(200, "text/javascript", SCRIPT.as_bytes()),
    );
    files.insert(
        "/nested/dir/pixel.png".to_owned(),
        reply(200, "image/png", BLUE_PNG),
    );
    files.insert(
        "/nested/dir/face.ttf".to_owned(),
        reply(200, "font/ttf", font),
    );
    Site::start(files)
}

struct Reply {
    status: u16,
    content_type: String,
    location: Option<String>,
    body: Vec<u8>,
}

fn reply(status: u16, content_type: &str, body: &[u8]) -> Reply {
    Reply {
        status,
        content_type: content_type.to_owned(),
        location: None,
        body: body.to_vec(),
    }
}

fn redirect(location: &str) -> Reply {
    Reply {
        status: 302,
        content_type: "text/plain".to_owned(),
        location: Some(location.to_owned()),
        body: Vec::new(),
    }
}

struct Site {
    address: SocketAddr,
    files: Arc<Mutex<HashMap<String, Reply>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Site {
    fn start(files: HashMap<String, Reply>) -> Result<Self, TestError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let files = Arc::new(Mutex::new(files));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_files = Arc::clone(&files);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || accept_loop(listener, &thread_files, &thread_shutdown));
        Ok(Self {
            address,
            files,
            shutdown,
            handle: Some(handle),
        })
    }

    fn clear_files(&self) {
        if let Ok(mut guard) = self.files.lock() {
            guard.clear();
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    files: &Mutex<HashMap<String, Reply>>,
    shutdown: &AtomicBool,
) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut socket, _)) => {
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = socket.set_write_timeout(Some(Duration::from_secs(2)));
                let target = read_target(&mut socket);
                let reply = files
                    .lock()
                    .ok()
                    .and_then(|guard| guard.get(&target).map(clone_reply))
                    .unwrap_or_else(|| reply(404, "text/plain", b"missing"));
                let _ = write_reply(&mut socket, &reply);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    drop(listener);
}

fn clone_reply(reply: &Reply) -> Reply {
    Reply {
        status: reply.status,
        content_type: reply.content_type.clone(),
        location: reply.location.clone(),
        body: reply.body.clone(),
    }
}

fn read_target(socket: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while buffer.len() < 65_536 {
        if socket.read(&mut byte).ok() != Some(1) {
            break;
        }
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    text.split_whitespace().nth(1).unwrap_or("/").to_owned()
}

fn write_reply(socket: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let location = reply
        .location
        .as_deref()
        .map(|value| format!("location: {value}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {} OK\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n{location}\r\n",
        reply.status,
        reply.content_type,
        reply.body.len()
    );
    socket.write_all(head.as_bytes())?;
    socket.write_all(&reply.body)?;
    socket.flush()
}

struct Decoded {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn decode(png: &[u8]) -> Result<Decoded, TestError> {
    let image = ae_codec::decode_png(png)?;
    Ok(Decoded {
        width: image.width(),
        height: image.height(),
        rgba: image.rgba().to_vec(),
    })
}

impl Decoded {
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * self.width + x) * 4) as usize;
        let bytes = &self.rgba[index..index + 4];
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    }
}

#[test]
fn shared_subresource_cache_reuses_fetched_assets_across_renders() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/index.html".to_owned(),
        reply(
            200,
            "text/html",
            b"<!doctype html><link rel=stylesheet href=\"style.css\"><div id=css></div><img src=\"pixel.png\" alt=\"\">",
        ),
    );
    files.insert(
        "/style.css".to_owned(),
        reply(
            200,
            "text/css",
            b"html,body{margin:0;width:40px;height:32px}#css{position:absolute;left:0;top:0;width:8px;height:8px;background:#00ff00}img{position:absolute;left:8px;top:0;width:8px;height:8px}",
        ),
    );
    files.insert("/pixel.png".to_owned(), reply(200, "image/png", BLUE_PNG));
    let site = Site::start(files)?;

    let cache = SharedSubresourceCache::new();
    assert!(cache.is_empty());
    let mut options = RenderOptions::new(40.0);
    options.subresource_cache = Some(cache.clone());

    let url = site.url("/index.html");
    let first = render_url(&url, &options)?;
    assert_eq!(decode(&first.png)?.pixel(2, 2), [0, 255, 0, 255]);
    assert_eq!(decode(&first.png)?.pixel(10, 2), [0, 0, 255, 255]);
    assert!(cache.len() >= 2);

    // Clear all subresources on the server so a second render must rely on
    // `SharedSubresourceCache` for the stylesheet and image.
    site.clear_files();
    let html = "<!doctype html><link rel=stylesheet href=\"style.css\"><div id=css></div><img src=\"pixel.png\" alt=\"\">";
    options.document_url = Some(url);
    let second = ae_shell_headless::render::render_html(html, &options)?;
    assert!(
        second.resource_errors.is_empty(),
        "{:?}",
        second.resource_errors
    );
    assert_eq!(decode(&second.png)?.pixel(2, 2), [0, 255, 0, 255]);
    assert_eq!(decode(&second.png)?.pixel(10, 2), [0, 0, 255, 255]);

    cache.clear();
    assert!(cache.is_empty());
    Ok(())
}

#[test]
fn stylesheet_relative_urls_resolve_against_stylesheet_base_over_http() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/pages/article.html".to_owned(),
        reply(
            200,
            "text/html",
            b"<!doctype html><link rel=stylesheet href=\"/assets/css/theme.css\"><div id=tile></div>",
        ),
    );
    files.insert(
        "/assets/css/theme.css".to_owned(),
        reply(
            200,
            "text/css",
            b"html,body{margin:0}#tile{width:16px;height:16px;background-image:url('../img/blue.png')}",
        ),
    );
    files.insert(
        "/assets/img/blue.png".to_owned(),
        reply(200, "image/png", BLUE_PNG),
    );
    let site = Site::start(files)?;
    let page = render_url(&site.url("/pages/article.html"), &RenderOptions::new(32.0))?;
    assert!(
        page.resource_errors.is_empty(),
        "{:?}",
        page.resource_errors
    );
    assert_eq!(decode(&page.png)?.pixel(4, 4), [0, 0, 255, 255]);
    Ok(())
}

/// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`").
/// Over HTTP, a dynamically appended `<link rel="stylesheet">` fetches the
/// stylesheet, fires `load` on HTTP 200 (exposing `link.sheet.cssRules` and
/// painting its rules into the page), and fires `error` on HTTP 404.
#[test]
fn dynamic_stylesheet_link_fires_load_and_error_over_http_and_exposes_cssom_rules()
-> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/index.html".to_owned(),
        reply(
            200,
            "text/html",
            br#"<!doctype html>
            <html><head>
            <script type="module">
              function preloadCss(href) {
                const link = document.createElement('link');
                link.rel = 'stylesheet';
                link.href = href;
                document.head.appendChild(link);
                return new Promise((resolve, reject) => {
                  link.addEventListener('load', () => resolve(link));
                  link.addEventListener('error', () => reject(new Error('css-error:' + href)));
                });
              }
              const okLink = await preloadCss('/chunk.css');
              const ruleCount = okLink.sheet ? okLink.sheet.cssRules.length : -1;
              let missingResult = 'unexpected-load';
              try {
                await preloadCss('/missing.css');
              } catch (err) {
                missingResult = err.message;
              }
              const box = document.createElement('div');
              box.id = (ruleCount === 2 && missingResult === 'css-error:/missing.css')
                ? 'hydrated'
                : 'failed';
              box.textContent = ruleCount + '|' + missingResult;
              document.body.appendChild(box);
            </script>
            </head><body></body></html>"#,
        ),
    );
    files.insert(
        "/chunk.css".to_owned(),
        reply(
            200,
            "text/css",
            b"html,body{margin:0;padding:0}#hydrated{width:32px;height:32px;background:#00ff00;color:#00ff00}",
        ),
    );
    let site = Site::start(files)?;
    let page = render_url(&site.url("/index.html"), &RenderOptions::new(32.0))?;
    assert_eq!(
        page.diagnostics.script_errors, 0,
        "unexpected script errors: {:?}",
        page.script_error_messages
    );
    // The hydrated div painted green via the dynamically loaded stylesheet.
    assert_eq!(decode(&page.png)?.pixel(4, 4), [0, 255, 0, 255]);
    Ok(())
}
