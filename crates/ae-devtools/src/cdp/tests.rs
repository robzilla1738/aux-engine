//! Unit, loopback HTTP/WebSocket, and pipe transport tests for CDP (`DEV-01`).

use std::io::{Cursor, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ae_net::realtime::{WsDecoder, WsOpcode, encode_ws_frame, websocket_key};

use super::pipe::serve_pipe;
use super::server::start;
use super::transport::{
    CdpHistoryEntry, CdpKeyEvent, CdpMouseEvent, CdpServerState, CdpTargetBackend,
};
use crate::json::{self, Json};
use crate::webdriver::{CookieRecord, WindowRect};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const SAMPLE_PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];

struct MockTarget {
    url: String,
    title: String,
    clicks: Vec<(f64, f64, String)>,
    preload_scripts: Vec<(String, String)>,
    rect: WindowRect,
    cookies: Vec<CookieRecord>,
}

impl MockTarget {
    fn new() -> Self {
        Self {
            url: "about:blank".to_owned(),
            title: "Mock".to_owned(),
            clicks: Vec::new(),
            preload_scripts: Vec::new(),
            rect: WindowRect {
                x: 0,
                y: 0,
                width: 1024,
                height: 768,
            },
            cookies: Vec::new(),
        }
    }
}

impl CdpTargetBackend for MockTarget {
    fn navigate(&mut self, url: &str) -> Result<(), String> {
        url.clone_into(&mut self.url);
        self.title = format!("Page:{url}");
        Ok(())
    }
    fn reload(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn current_url(&self) -> String {
        self.url.clone()
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn navigation_history(&self) -> (usize, Vec<CdpHistoryEntry>) {
        (
            0,
            vec![CdpHistoryEntry {
                url: self.url.clone(),
                title: self.title.clone(),
            }],
        )
    }
    fn add_preload_script(&mut self, source: &str) -> String {
        let id = format!("preload-{}", self.preload_scripts.len() + 1);
        self.preload_scripts.push((id.clone(), source.to_owned()));
        id
    }
    fn remove_preload_script(&mut self, identifier: &str) -> bool {
        let before = self.preload_scripts.len();
        self.preload_scripts.retain(|(id, _)| id != identifier);
        self.preload_scripts.len() != before
    }
    fn window_rect(&self) -> WindowRect {
        self.rect
    }
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, String> {
        self.rect = rect;
        Ok(rect)
    }
    fn dispatch_mouse_event(&mut self, event: &CdpMouseEvent) -> Result<(), String> {
        self.clicks
            .push((event.x, event.y, event.event_type.clone()));
        Ok(())
    }
    fn dispatch_key_event(&mut self, _event: &CdpKeyEvent) -> Result<(), String> {
        Ok(())
    }
    fn insert_text(&mut self, _text: &str) -> Result<(), String> {
        Ok(())
    }
    fn capture_screenshot_png(&mut self) -> Result<Vec<u8>, String> {
        Ok(SAMPLE_PNG.to_vec())
    }
    fn cookies(&mut self) -> Vec<CookieRecord> {
        self.cookies.clone()
    }
    fn set_cookie(&mut self, cookie: CookieRecord) -> Result<(), String> {
        self.cookies.retain(|c| c.name != cookie.name);
        self.cookies.push(cookie);
        Ok(())
    }
    fn delete_cookie(&mut self, name: &str) -> Result<(), String> {
        self.cookies.retain(|c| c.name != name);
        Ok(())
    }
    fn clear_cookies(&mut self) {
        self.cookies.clear();
    }
    fn forward_session_cdp(&mut self, message: &str) -> (String, Vec<String>) {
        let Ok(req) = json::parse(message) else {
            return (
                r#"{"id":null,"error":{"code":-32700,"message":"parse error"}}"#.to_owned(),
                Vec::new(),
            );
        };
        let id = req.field("id").cloned().unwrap_or(Json::Null);
        let method = req.field("method").and_then(Json::as_str).unwrap_or("");
        if method == "Runtime.evaluate" {
            let expr = req
                .params_field("expression")
                .and_then(Json::as_str)
                .unwrap_or("");
            let value = if expr == "clicks" {
                self.clicks.len().to_string()
            } else {
                self.url.clone()
            };
            let reply = Json::object([
                ("id", id),
                (
                    "result",
                    Json::object([(
                        "result",
                        Json::object([
                            ("type", Json::string("string")),
                            ("value", Json::string(&value)),
                        ]),
                    )]),
                ),
            ]);
            return (json::stringify(&reply), Vec::new());
        }
        let reply = Json::object([
            ("id", id),
            (
                "error",
                Json::object([
                    ("code", Json::number(&-32_000)),
                    ("message", Json::string(&format!("{method}: unsupported"))),
                ]),
            ),
        ]);
        (json::stringify(&reply), Vec::new())
    }
}

fn new_state() -> Result<CdpServerState, String> {
    CdpServerState::new(
        Box::new(|| Ok(Box::new(MockTarget::new()))),
        "test-browser-1",
        "127.0.0.1:0",
        vec!["--remote-debugging-port=0".to_owned()],
    )
}

fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &str,
) -> TestResult<(u16, String)> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let wire = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{extra_headers}Connection: close\r\n\r\n"
    );
    stream.write_all(wire.as_bytes())?;
    stream.flush()?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("missing HTTP separator")?;
    let code: u16 = head
        .lines()
        .next()
        .ok_or("missing status line")?
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    Ok((code, body.to_owned()))
}

fn ws_handshake(addr: SocketAddr, path: &str) -> TestResult<TcpStream> {
    let mut ws = TcpStream::connect(addr)?;
    ws.set_read_timeout(Some(Duration::from_secs(5)))?;
    let key = websocket_key([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    ws.write_all(req.as_bytes())?;
    ws.flush()?;
    let mut resp = [0u8; 1024];
    let n = ws.read(&mut resp)?;
    let hdr = std::str::from_utf8(&resp[..n])?;
    if !hdr.starts_with("HTTP/1.1 101") {
        return Err(format!("expected 101, got: {hdr}").into());
    }
    Ok(ws)
}

fn ws_send_recv(
    ws: &mut TcpStream,
    decoder: &mut WsDecoder,
    msg: &str,
    expect: usize,
) -> TestResult<Vec<String>> {
    let frame = encode_ws_frame(true, WsOpcode::Text, msg.as_bytes(), Some([4, 3, 2, 1]));
    ws.write_all(&frame)?;
    ws.flush()?;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while out.len() < expect {
        let n = ws.read(&mut buf)?;
        if n == 0 {
            return Err("unexpected ws EOF".into());
        }
        for f in decoder.push(&buf[..n])? {
            if f.opcode == WsOpcode::Text {
                out.push(String::from_utf8(f.payload)?);
            }
        }
    }
    Ok(out)
}

#[test]
fn discovery_endpoints_and_origin_guard() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();

    let (code, version) = http_req(addr, "GET", "/json/version", "")?;
    assert_eq!(code, 200);
    assert!(version.contains("/devtools/browser/test-browser-1"));
    assert!(version.contains("\"V8-Version\":\"ae-js-vm\""));

    let (code, list) = http_req(addr, "GET", "/json/list", "")?;
    assert_eq!(code, 200);
    assert!(list.contains("/devtools/page/aux-target-1"));
    assert_eq!(http_req(addr, "GET", "/json", "")?.0, 200);

    let (code, proto) = http_req(addr, "GET", "/json/protocol", "")?;
    assert_eq!(code, 200);
    assert!(proto.contains("Page.captureScreenshot") || proto.contains("captureScreenshot"));
    assert!(proto.contains("Input"));

    // Chrome 111+ CSRF defense: GET /json/new must be rejected with 405.
    assert_eq!(
        http_req(addr, "GET", "/json/new?https://example.test", "")?.0,
        405
    );

    let (code, created) = http_req(addr, "PUT", "/json/new?https://example.test/page", "")?;
    assert_eq!(code, 200);
    let tid = json::parse(&created)?
        .field("id")
        .and_then(Json::as_str)
        .ok_or("missing created id")?
        .to_owned();
    assert_eq!(
        http_req(addr, "GET", &format!("/json/activate/{tid}"), "")?.0,
        200
    );
    assert_eq!(
        http_req(addr, "GET", &format!("/json/close/{tid}"), "")?.0,
        200
    );
    assert_eq!(
        http_req(addr, "GET", &format!("/json/close/{tid}"), "")?.0,
        404
    );

    // Cross-origin WebSocket upgrade must be rejected with 403.
    let key = websocket_key([5; 16]);
    let (code, _) = http_req(
        addr,
        "GET",
        "/devtools/browser/test-browser-1",
        &format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: https://evil.example\r\n"
        ),
    )?;
    assert_eq!(code, 403);

    // Unknown page target WebSocket endpoint must return 404.
    let (code, _) = http_req(
        addr,
        "GET",
        "/devtools/page/does-not-exist",
        &format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        ),
    )?;
    assert_eq!(code, 404);

    server.shutdown();
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn websocket_flat_session_fragmentation_and_screenshot() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();
    let mut ws = ws_handshake(addr, "/devtools/browser/test-browser-1")?;
    let mut decoder = WsDecoder::default();

    let attached = ws_send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":1,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#,
        2,
    )?;
    let attach_ev = attached
        .iter()
        .find(|m| m.contains("Target.attachedToTarget"))
        .ok_or("missing attachedToTarget")?;
    let sid = json::parse(attach_ev)?
        .params_field("sessionId")
        .and_then(Json::as_str)
        .ok_or("missing sessionId")?
        .to_owned();

    // Page domain events (frameNavigated) only flow after Page.enable,
    // matching Chrome's enable gating.
    let enabled = ws_send_recv(
        &mut ws,
        &mut decoder,
        &format!(r#"{{"id":9,"sessionId":"{sid}","method":"Page.enable"}}"#),
        1,
    )?;
    assert!(enabled.iter().any(|m| m.contains("\"id\":9")));

    // Send a fragmented client text frame across two RFC 6455 frames.
    let full = format!(
        r#"{{"id":2,"sessionId":"{sid}","method":"Page.navigate","params":{{"url":"https://cdp.test/home"}}}}"#
    );
    let mid = full.len() / 2;
    let f1 = encode_ws_frame(
        false,
        WsOpcode::Text,
        &full.as_bytes()[..mid],
        Some([1, 2, 3, 4]),
    );
    let f2 = encode_ws_frame(
        true,
        WsOpcode::Continuation,
        &full.as_bytes()[mid..],
        Some([5, 6, 7, 8]),
    );
    ws.write_all(&f1)?;
    ws.write_all(&f2)?;
    ws.flush()?;
    let mut nav_msgs = Vec::new();
    let mut buf = [0u8; 8192];
    while !(nav_msgs.iter().any(|m: &String| m.contains("\"id\":2"))
        && nav_msgs
            .iter()
            .any(|m: &String| m.contains("Page.frameNavigated")))
    {
        let n = ws.read(&mut buf)?;
        for frame in decoder.push(&buf[..n])? {
            if frame.opcode == WsOpcode::Text {
                nav_msgs.push(String::from_utf8(frame.payload)?);
            }
        }
    }
    assert!(
        nav_msgs
            .iter()
            .all(|m| m.contains(&format!("\"sessionId\":\"{sid}\"")))
    );
    assert!(nav_msgs.iter().any(|m| m.contains("Page.frameNavigated")));

    let mouse = ws_send_recv(
        &mut ws,
        &mut decoder,
        &format!(
            r#"{{"id":3,"sessionId":"{sid}","method":"Input.dispatchMouseEvent","params":{{"type":"mouseReleased","x":42,"y":24,"button":"left","clickCount":1}}}}"#
        ),
        1,
    )?;
    assert!(!mouse[0].contains("\"error\""));

    let eval = ws_send_recv(
        &mut ws,
        &mut decoder,
        &format!(
            r#"{{"id":4,"sessionId":"{sid}","method":"Runtime.evaluate","params":{{"expression":"clicks"}}}}"#
        ),
        1,
    )?;
    assert!(eval[0].contains("\"value\":\"1\""), "{}", eval[0]);

    let shot = ws_send_recv(
        &mut ws,
        &mut decoder,
        &format!(r#"{{"id":5,"sessionId":"{sid}","method":"Page.captureScreenshot"}}"#),
        1,
    )?;
    assert!(shot[0].contains("iVBORw0KGgoAAA=="), "{}", shot[0]);

    let bad_sid = ws_send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":6,"sessionId":"aux-session-nope","method":"Page.captureScreenshot"}"#,
        1,
    )?;
    assert!(bad_sid[0].contains("-32001"));

    // Direct page WebSocket endpoint does not require sessionId.
    let mut page_ws = ws_handshake(addr, "/devtools/page/aux-target-1")?;
    let mut page_dec = WsDecoder::default();
    let page_shot = ws_send_recv(
        &mut page_ws,
        &mut page_dec,
        r#"{"id":7,"method":"Page.captureScreenshot"}"#,
        1,
    )?;
    assert!(page_shot[0].contains("iVBORw0KGgoAAA=="));

    let close = ws_send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":8,"method":"Browser.close"}"#,
        1,
    )?;
    assert!(close[0].contains("\"id\":8"));
    server.shutdown();
    Ok(())
}

#[test]
fn pipe_transport_handles_framing_errors_and_browser_close() -> TestResult<()> {
    let mut input = Vec::new();
    for msg in [
        r#"{"id":1,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#,
        "{broken",
        r#"{"id":2,"sessionId":"aux-session-1","method":"Page.captureScreenshot"}"#,
        r#"{"id":3,"method":"Browser.close"}"#,
        r#"{"id":4,"method":"Browser.getVersion"}"#,
    ] {
        input.extend_from_slice(msg.as_bytes());
        input.push(0);
    }
    let mut output = Vec::new();
    let mut state = new_state()?;
    let stop = AtomicBool::new(false);
    serve_pipe(Cursor::new(input), &mut output, &mut state, &stop)?;

    let messages: Vec<&str> = output
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(std::str::from_utf8)
        .collect::<Result<_, _>>()?;
    assert!(
        messages
            .iter()
            .any(|m| m.contains("Target.attachedToTarget"))
    );
    assert!(messages.iter().any(|m| m.contains("-32700")));
    assert!(messages.iter().any(|m| m.contains("iVBORw0KGgoAAA==")));
    assert!(messages.iter().any(|m| m.contains("\"id\":3")));
    assert!(
        !messages.iter().any(|m| m.contains("\"id\":4")),
        "pipe must stop after Browser.close"
    );
    Ok(())
}

#[test]
fn set_download_behavior_validates_and_records() -> Result<(), String> {
    let mut state = new_state()?;
    let bad = state.dispatch_message(
        None,
        r#"{"id":1,"method":"Browser.setDownloadBehavior","params":{"behavior":"sideways"}}"#,
    );
    assert!(bad.response.contains("error"), "unknown behavior must fail");
    let ok = state.dispatch_message(
        None,
        r#"{"id":2,"method":"Browser.setDownloadBehavior","params":{"behavior":"deny"}}"#,
    );
    assert!(!ok.response.contains("error"), "{}", ok.response);
    assert_eq!(state.download_behavior, "deny");
    Ok(())
}

/// A Host header that does not name this server (DNS rebinding shape) is
/// refused, as is a request with no Host at all; an IP literal or
/// `localhost` with the bound port is accepted.
#[test]
fn host_header_must_name_the_server() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();

    let send_raw = |headers: &str| -> TestResult<u16> {
        let mut stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let wire = format!("GET /json/version HTTP/1.1\r\n{headers}Connection: close\r\n\r\n");
        stream.write_all(wire.as_bytes())?;
        stream.flush()?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw)?;
        Ok(raw
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .ok_or("missing status")?)
    };

    assert_eq!(send_raw("Host: rebinder.example\r\n")?, 400);
    assert_eq!(send_raw("Host: rebinder.example:1\r\n")?, 400);
    assert_eq!(send_raw("")?, 400, "a request without Host is refused");
    assert_eq!(
        send_raw(&format!("Host: localhost:{}\r\n", addr.port()))?,
        200
    );
    assert_eq!(send_raw(&format!("Host: {addr}\r\n"))?, 200);
    assert_eq!(
        send_raw(&format!(
            "Host: 127.0.0.1:{}\r\n",
            addr.port().wrapping_add(1)
        ))?,
        400,
        "the port must be this server's"
    );
    Ok(())
}

/// Origins are compared exactly: a host that merely starts with an allowed
/// host name is refused, and nothing is allowed until the launcher says so.
#[test]
fn websocket_origin_allowlist_is_exact_and_off_by_default() -> TestResult<()> {
    let mut state = new_state()?;
    state.set_allowed_origins(vec!["http://devhost.test:9333".to_owned()]);
    let server = start("127.0.0.1:0".parse()?, state)?;
    let addr = server.local_addr();
    let key = websocket_key([7; 16]);
    let upgrade = |origin: &str| -> TestResult<u16> {
        let (code, _) = http_req(
            addr,
            "GET",
            "/devtools/browser/test-browser-1",
            &format!(
                "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\n"
            ),
        )?;
        Ok(code)
    };
    // Look-alike hosts share only a prefix with a plausible local origin.
    assert_eq!(upgrade("http://localhost.evil.example")?, 403);
    assert_eq!(upgrade("http://127.0.0.1.evil.example")?, 403);
    // Even genuinely local origins need the explicit flag.
    assert_eq!(upgrade("http://localhost")?, 403);
    assert_eq!(
        upgrade("http://devhost.test:9333/")?,
        403,
        "exact match only"
    );
    // The explicitly allowed origin, compared case-insensitively, passes
    // (101 upgrades are not plain HTTP; a non-403/404 read path proves it).
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let wire = format!(
        "GET /devtools/browser/test-browser-1 HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: HTTP://DEVHOST.TEST:9333\r\n\r\n"
    );
    stream.write_all(wire.as_bytes())?;
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf)?;
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    Ok(())
}

/// One idle connection must not block other clients: the accept loop serves
/// connections concurrently.
#[test]
fn idle_connection_does_not_block_other_requests() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();
    // Connect and send nothing; with a serial accept loop this would hold
    // the server until its header deadline.
    let idle = TcpStream::connect(addr)?;
    let (code, _) = http_req(addr, "GET", "/json/version", "")?;
    assert_eq!(code, 200);
    drop(idle);
    Ok(())
}

fn read_close_code(stream: &mut TcpStream) -> TestResult<u16> {
    let mut decoder = WsDecoder::default();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err("connection closed without a close frame".into());
        }
        for frame in decoder.push(&buf[..n]).map_err(|e| e.to_string())? {
            if frame.opcode == WsOpcode::Close {
                let code = u16::from_be_bytes([
                    frame.payload.first().copied().unwrap_or_default(),
                    frame.payload.get(1).copied().unwrap_or_default(),
                ]);
                return Ok(code);
            }
        }
    }
}

/// RFC 6455 §5.1: an unmasked client frame ends the connection with close
/// code 1002.
#[test]
fn unmasked_client_frame_closes_1002() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();
    let mut ws = ws_handshake(addr, "/devtools/browser/test-browser-1")?;
    let frame = encode_ws_frame(
        true,
        WsOpcode::Text,
        br#"{"id":1,"method":"Browser.getVersion"}"#,
        None,
    );
    ws.write_all(&frame)?;
    ws.flush()?;
    assert_eq!(read_close_code(&mut ws)?, 1002);
    Ok(())
}

/// RFC 6455 §8.1: a text frame that is not UTF-8 ends the connection with
/// close code 1007.
#[test]
fn invalid_utf8_text_frame_closes_1007() -> TestResult<()> {
    let server = start("127.0.0.1:0".parse()?, new_state()?)?;
    let addr = server.local_addr();
    let mut ws = ws_handshake(addr, "/devtools/browser/test-browser-1")?;
    let frame = encode_ws_frame(
        true,
        WsOpcode::Text,
        &[0xFF, 0xFE, 0x80],
        Some([9, 8, 7, 6]),
    );
    ws.write_all(&frame)?;
    ws.flush()?;
    assert_eq!(read_close_code(&mut ws)?, 1007);
    Ok(())
}

/// A client that turned on target discovery hears about targets other
/// clients (here: `PUT /json/new`) create and close.
#[test]
fn discovery_subscribers_hear_about_foreign_targets() -> TestResult<()> {
    let mut state = new_state()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let client = state.register_subscriber(tx);
    let enable = state.dispatch_message_as(
        Some(client),
        None,
        r#"{"id":1,"method":"Target.setDiscoverTargets","params":{"discover":true}}"#,
    );
    assert!(!enable.response.contains("error"));
    let created = state.handle_http("PUT", "/json/new?https://example.test/x");
    assert_eq!(created.status, 200);
    let event = rx.try_recv().map_err(|e| e.to_string())?;
    assert!(event.contains("Target.targetCreated"), "{event}");
    let new_id = json::parse(&created.body)?
        .field("id")
        .and_then(Json::as_str)
        .ok_or("missing id")?
        .to_owned();
    let closed = state.handle_http("GET", &format!("/json/close/{new_id}"));
    assert_eq!(closed.status, 200);
    let destroyed = rx.try_recv().map_err(|e| e.to_string())?;
    assert!(destroyed.contains("Target.targetDestroyed"), "{destroyed}");
    Ok(())
}
